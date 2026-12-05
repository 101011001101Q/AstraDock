//! Per-window center-style controller and physical frame adapter.

use std::f64::consts::FRAC_PI_2;

use crate::config::{Anchor, MonitorProfile};
use crate::dock::{
    easing::{click_scale_from_elapsed, hover_follow_t, lerp_with_threshold},
    frame::{antialias_margin_px, PxRect},
    layout::normalized_to_scene,
    params::{scene_to_pixel_scale, DockParams, MonitorRect, RawParams, CONVERGE_THRESHOLD},
    profile_view::{binding_at, display_order},
};
use crate::settings::params::{effective_bool, effective_number};

use super::{cluster, eightway, Glyph, Hit, Point, Shape, Slot, WorkArea};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CenterStyle {
    Cluster,
    EightWay,
}

impl CenterStyle {
    pub fn from_profile(profile: &MonitorProfile) -> Option<Self> {
        match profile.layout.dock_style.as_deref() {
            Some("orbit") => Some(Self::Cluster),
            Some("eightway") => Some(Self::EightWay),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CenterPlacement {
    /// Monitor and work area in virtual-screen physical pixels.
    pub monitor: MonitorRect,
    pub work: MonitorRect,
    /// Client-area origin in virtual-screen physical pixels.
    pub client_origin: (i32, i32),
    pub client_size: (i32, i32),
    pub generation: u64,
}

impl CenterPlacement {
    pub fn client_to_screen(self, point: Point) -> Point {
        Point::new(
            point.x + f64::from(self.client_origin.0),
            point.y + f64::from(self.client_origin.1),
        )
    }

    fn screen_to_client(self, point: Point) -> Point {
        Point::new(
            point.x - f64::from(self.client_origin.0),
            point.y - f64::from(self.client_origin.1),
        )
    }

    fn scene_to_client(self, glyph: Glyph) -> PhysicalGlyph {
        let k = scene_to_pixel_scale(self.monitor);
        let cx = f64::from(self.monitor.left) + f64::from(self.monitor.width()) / 2.0;
        let cy = f64::from(self.monitor.top) + f64::from(self.monitor.height()) / 2.0;
        PhysicalGlyph {
            center: self
                .screen_to_client(Point::new(cx + glyph.center.x * k, cy - glyph.center.y * k)),
            side: glyph.side * k,
            shape: glyph.shape,
        }
    }

    fn work(self) -> Option<(WorkArea, PxRect)> {
        let left = self.monitor.left.max(self.work.left);
        let right = self.monitor.right.min(self.work.right);
        let top = self.monitor.top.max(self.work.top);
        let bottom = self.monitor.bottom.min(self.work.bottom);
        if left >= right || top >= bottom || self.client_size.0 < 0 || self.client_size.1 < 0 {
            return None;
        }
        let k = scene_to_pixel_scale(self.monitor);
        let cx = f64::from(self.monitor.left) + f64::from(self.monitor.width()) / 2.0;
        let cy = f64::from(self.monitor.top) + f64::from(self.monitor.height()) / 2.0;
        let work = WorkArea {
            left: (f64::from(left) - cx) / k,
            right: (f64::from(right) - cx) / k,
            bottom: (cy - f64::from(bottom)) / k,
            top: (cy - f64::from(top)) / k,
        };
        let clip = PxRect::new(
            left.saturating_sub(self.client_origin.0)
                .clamp(0, self.client_size.0),
            top.saturating_sub(self.client_origin.1)
                .clamp(0, self.client_size.1),
            right
                .saturating_sub(self.client_origin.0)
                .clamp(0, self.client_size.0),
            bottom
                .saturating_sub(self.client_origin.1)
                .clamp(0, self.client_size.1),
        );
        Some((work, clip))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhysicalGlyph {
    /// Center in window client pixels, positive Y down.
    pub center: Point,
    pub side: f64,
    pub shape: Shape,
}

impl PhysicalGlyph {
    pub fn contains(self, point: Point) -> bool {
        Glyph {
            center: Point::new(self.center.x, -self.center.y),
            side: self.side,
            shape: self.shape,
        }
        .contains(Point::new(point.x, -point.y))
    }

    /// A convex client-pixel contour with the standard antialias reserve.
    /// The host intersects the complete contour with Frame.region.clip.
    pub fn contour(self) -> Vec<(i32, i32)> {
        if !self.side.is_finite() || self.side <= 0.0 {
            return Vec::new();
        }
        let padding = f64::from(antialias_margin_px(self.side));
        let (radius, inset, rotation) = match self.shape {
            Shape::Circle => (self.side / 2.0 + padding, 0.0, 0.0),
            Shape::RoundedSquare {
                corner_ratio,
                screen_rotation,
            } => {
                let radius = self.side * corner_ratio.clamp(0.0, 0.5);
                (radius + padding, self.side / 2.0 - radius, screen_rotation)
            }
        };
        // Limit chord sagitta before pixel rounding to a quarter pixel.
        let step = 2.0 * (1.0 - 0.25 / radius).acos();
        let parts = ((FRAC_PI_2 / step).ceil() as usize).clamp(2, 128);
        let (sin, cos) = rotation.sin_cos();
        let mut points = Vec::with_capacity(4 * (parts + 1));
        let corners = [
            (inset, inset),
            (-inset, inset),
            (-inset, -inset),
            (inset, -inset),
        ];
        for (quarter, (corner_x, corner_y)) in corners.into_iter().enumerate() {
            for segment in 0..=parts {
                let angle = (quarter as f64 + segment as f64 / parts as f64) * FRAC_PI_2;
                let x = corner_x + radius * angle.cos();
                let y = corner_y + radius * angle.sin();
                let point = (
                    (self.center.x + x * cos - y * sin).round() as i32,
                    (self.center.y + x * sin + y * cos).round() as i32,
                );
                if points.last() != Some(&point) {
                    points.push(point);
                }
            }
        }
        if points.first() == points.last() {
            points.pop();
        }
        points
    }
}

/// Union these contours, then intersect once with the client/work rectangle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CenterRegion {
    pub clip: PxRect,
    pub contours: Vec<Vec<(i32, i32)>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CenterSlotFrame {
    pub id: String,
    pub binding_id: Option<String>,
    /// Zero-based position in the current profile's display order.
    pub display_index: usize,
    pub visual: PhysicalGlyph,
    pub capture: PhysicalGlyph,
    pub opacity: f64,
}

impl CenterSlotFrame {
    pub fn is_visible(&self) -> bool {
        self.opacity > 0.01 && self.visual.side > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CenterHubFrame {
    pub visual: PhysicalGlyph,
    pub capture: PhysicalGlyph,
    pub opacity: f64,
    pub logo_ratio: f64,
}

impl CenterHubFrame {
    pub fn is_visible(self) -> bool {
        self.opacity > 0.01 && self.visual.side > 0.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CenterFrame {
    pub style: CenterStyle,
    pub generation: u64,
    /// Compare for equivalent SetWindowRgn operations within this runtime.
    pub region_revision: u64,
    pub region: CenterRegion,
    pub slots: Vec<CenterSlotFrame>,
    pub hub: CenterHubFrame,
    pub fits: bool,
    placement: CenterPlacement,
    observation_radius: f64,
    profile_revision: u64,
    ticket: u64,
}

impl CenterFrame {
    pub fn hit_client(&self, cursor: Point) -> Option<Hit<'_>> {
        let bounds = self.region.clip;
        if !(cursor.x >= f64::from(bounds.left)
            && cursor.x < f64::from(bounds.right)
            && cursor.y >= f64::from(bounds.top)
            && cursor.y < f64::from(bounds.bottom))
        {
            return None;
        }
        if self.hub.is_visible() && self.hub.capture.contains(cursor) {
            return Some(Hit::Hub);
        }
        self.visible_slots()
            .rev()
            .find(|slot| slot.capture.contains(cursor))
            .map(|slot| Hit::Slot {
                id: &slot.id,
                display_index: slot.display_index,
            })
    }

    pub fn hit_screen(&self, cursor: Point) -> Option<Hit<'_>> {
        self.hit_client(self.placement.screen_to_client(cursor))
    }

    pub fn observes_screen(&self, cursor: Point) -> bool {
        let p = self.placement.screen_to_client(cursor);
        let hub = self.hub.capture.center;
        self.hub.is_visible() && (p.x - hub.x).hypot(p.y - hub.y) <= self.observation_radius
    }

    /// Paint in display order, followed by the hub. Use region.clip for drawing.
    pub fn visible_slots(&self) -> impl DoubleEndedIterator<Item = &CenterSlotFrame> {
        self.slots.iter().filter(|slot| slot.is_visible())
    }

    pub fn slot(&self, id: &str) -> Option<&CenterSlotFrame> {
        self.slots.iter().find(|slot| slot.id == id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activation {
    Hub,
    Empty { slot_id: String },
    Launch(LaunchRequest),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub monitor_id: String,
    pub slot_id: String,
    pub binding_id: String,
    ticket: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Press {
    Hub,
    Slot(String),
}

impl From<Hit<'_>> for Press {
    fn from(hit: Hit<'_>) -> Self {
        match hit {
            Hit::Hub => Self::Hub,
            Hit::Slot { id, .. } => Self::Slot(id.to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    size_ratio: f64,
    opacity: f64,
}

#[derive(Clone, Debug)]
struct ProfileSlot {
    id: String,
    binding_id: Option<String>,
    sample: Sample,
}

#[derive(Debug)]
enum Motion {
    Cluster(cluster::State),
    EightWay(eightway::State),
}

impl Motion {
    fn style(&self) -> CenterStyle {
        match self {
            Self::Cluster(_) => CenterStyle::Cluster,
            Self::EightWay(_) => CenterStyle::EightWay,
        }
    }

    fn open(&self) -> bool {
        match self {
            Self::Cluster(state) => matches!(
                state.phase(),
                cluster::Phase::Expanding | cluster::Phase::Expanded
            ),
            Self::EightWay(state) => state.is_open(),
        }
    }

    fn set_open(&mut self, open: bool) {
        if self.open() == open {
            return;
        }
        match self {
            Self::Cluster(state) => state.toggle(),
            Self::EightWay(state) => state.toggle(),
        }
    }
}

#[derive(Debug)]
struct Active {
    monitor_id: String,
    enabled: bool,
    draggable: bool,
    anchor: Anchor,
    raw: RawParams,
    mask_fraction: f64,
    corner_ratio: f64,
    slots: Vec<ProfileSlot>,
    motion: Motion,
    hub_alpha: f64,
    click: Option<(String, f64)>,
    open_before_summon: Option<bool>,
}

impl Active {
    fn hover_hit<'a>(&'a self, pressed: Option<&'a Press>) -> Option<Hit<'a>> {
        match pressed? {
            Press::Hub => Some(Hit::Hub),
            Press::Slot(id) => self
                .slots
                .iter()
                .position(|slot| slot.id == *id)
                .map(|display_index| Hit::Slot { id, display_index }),
        }
    }

    fn update_cluster_samples(&mut self, hover: Option<&Press>, dt: f64) -> bool {
        let follow = hover_follow_t(self.raw.anim_speed, self.raw.hover_smoothness, dt);
        let mut changed = false;
        for slot in &mut self.slots {
            let hovered = matches!(hover, Some(Press::Slot(id)) if *id == slot.id);
            let target = target_sample(&self.raw, hovered);
            changed |= !samples_settled(slot.sample, target);
            slot.sample.size_ratio = lerp_with_threshold(
                slot.sample.size_ratio,
                target.size_ratio,
                follow,
                CONVERGE_THRESHOLD,
            );
            slot.sample.opacity = lerp_with_threshold(
                slot.sample.opacity,
                target.opacity,
                follow,
                CONVERGE_THRESHOLD,
            );
        }
        changed
    }

    fn slot_target(&self, hover: bool) -> Sample {
        target_sample(&self.raw, hover)
    }
}

fn target_sample(raw: &RawParams, hover: bool) -> Sample {
    if hover {
        Sample {
            size_ratio: if raw.base_size > 0.0 {
                raw.hover_size / raw.base_size
            } else {
                1.0
            },
            opacity: raw.hover_alpha,
        }
    } else {
        Sample {
            size_ratio: 1.0,
            opacity: raw.base_alpha,
        }
    }
}

fn samples_settled(value: Sample, target: Sample) -> bool {
    (value.size_ratio - target.size_ratio).abs() < CONVERGE_THRESHOLD
        && (value.opacity - target.opacity).abs() < CONVERGE_THRESHOLD
}

#[derive(Debug, Default)]
pub struct CenterRuntime {
    active: Option<Active>,
    presented: Option<CenterFrame>,
    pointer: Option<Point>,
    pressed: Option<Press>,
    externally_held: bool,
    profile_revision: u64,
    ticket: u64,
    pending_launch: Option<u64>,
}

impl CenterRuntime {
    /// Refresh the current monitor's configuration. Style or identity changes
    /// start closed. An ordinary same-style refresh preserves transient motion.
    pub fn sync_profile(&mut self, profile: &MonitorProfile) -> Option<CenterStyle> {
        self.profile_revision = self.profile_revision.wrapping_add(1);
        self.ticket = self.ticket.wrapping_add(1);
        self.pending_launch = None;
        self.cancel_interaction();
        let Some(style) = CenterStyle::from_profile(profile) else {
            self.active = None;
            return None;
        };
        let number = |key| effective_number(&profile.params, key);
        let flag = |key| effective_bool(&profile.params, key);
        let enabled = profile.enabled && flag("enableDock");
        let raw = RawParams {
            base_size: number("baseSize"),
            hover_size: number("hoverSize"),
            base_alpha: number("basealpha"),
            hover_alpha: number("hoveralpha"),
            overall_scale: number("overallScale"),
            click_anim_scale: number("clickAnimScale"),
            click_anim_duration: number("clickAnimDuration"),
            anim_speed: number("animSpeed"),
            hover_smoothness: number("hoverSmoothness"),
            ..RawParams::L3
        };
        let existing = self.active.take().filter(|prior| {
            prior.monitor_id == profile.id
                && prior.motion.style() == style
                && prior.enabled == enabled
        });
        let cap = match style {
            CenterStyle::Cluster => cluster::MAX_ITEMS,
            CenterStyle::EightWay => eightway::MAX_ITEMS,
        };
        let slots = display_order(profile)
            .into_iter()
            .take(cap)
            .map(|id| {
                let binding_id = binding_at(profile, &id).map(|binding| binding.id.clone());
                let sample = existing
                    .as_ref()
                    .and_then(|prior| prior.slots.iter().find(|slot| slot.id == id))
                    .map(|slot| slot.sample)
                    .unwrap_or_else(|| target_sample(&raw, false));
                ProfileSlot {
                    id,
                    binding_id,
                    sample,
                }
            })
            .collect();
        let mut active = existing.unwrap_or_else(|| Active {
            monitor_id: profile.id.clone(),
            enabled,
            draggable: false,
            anchor: Anchor { x: 0.5, y: 0.5 },
            raw,
            mask_fraction: 1.0,
            corner_ratio: 0.5,
            slots: Vec::new(),
            motion: match style {
                CenterStyle::Cluster => Motion::Cluster(cluster::State::default()),
                CenterStyle::EightWay => Motion::EightWay(eightway::State::default()),
            },
            hub_alpha: raw.base_alpha,
            click: None,
            open_before_summon: None,
        });
        active.draggable = flag("enableDockDrag");
        active.anchor = profile
            .layout
            .cluster_anchor
            .unwrap_or(Anchor { x: 0.5, y: 0.5 })
            .clamped();
        active.raw = raw;
        active.mask_fraction = number("maskSize").clamp(0.5, 1.0);
        active.corner_ratio = if flag("roundedMask") {
            number("cornerRadius").clamp(0.0, 0.5)
        } else {
            0.0
        };
        active.slots = slots;
        self.active = Some(active);
        Some(style)
    }

    pub fn presented(&self) -> Option<&CenterFrame> {
        self.presented.as_ref()
    }

    pub fn draggable(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.enabled && active.draggable)
    }

    /// The host stores the returned anchor only after completing its drag.
    pub fn set_drag_anchor(&mut self, anchor: Anchor) -> Option<Anchor> {
        let active = self
            .active
            .as_mut()
            .filter(|active| active.enabled && active.draggable)?;
        let clamped = anchor.clamped();
        active.anchor = clamped;
        self.ticket = self.ticket.wrapping_add(1);
        Some(clamped)
    }

    pub fn anchor(&self) -> Option<Anchor> {
        self.active.as_ref().map(|active| active.anchor)
    }

    /// Closing/opening convergence for F27, independent of ambient F28 spin.
    pub fn transition_settled(&self) -> bool {
        let Some(active) = self.active.as_ref() else {
            return true;
        };
        match &active.motion {
            Motion::Cluster(state) => matches!(
                state.phase(),
                cluster::Phase::Collapsed | cluster::Phase::Expanded
            ),
            Motion::EightWay(state) => {
                let slots = layout_slots(&active.slots);
                let hover = self.pointer_state().0;
                !state.wants_frame(&slots, active.hover_hit(hover.as_ref()))
            }
        }
    }

    pub fn is_open(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.motion.open())
    }

    /// The host should report the OS pointer even when it is in a transparent gap.
    pub fn set_pointer(&mut self, screen: Option<Point>) {
        self.pointer = screen;
    }

    pub fn set_held(&mut self, held: bool) {
        self.externally_held = held;
    }

    pub fn cancel_interaction(&mut self) {
        self.pressed = None;
        self.externally_held = false;
    }

    /// Use this for both the hub drag handle and slot gestures.
    pub fn press(&mut self, screen: Point) -> Option<Hit<'_>> {
        self.set_pointer(Some(screen));
        if self.pressed.is_some() {
            return None;
        }
        let hit = self.current_input_frame()?.hit_screen(screen)?;
        self.pressed = Some(hit.into());
        self.current_input_frame()?.hit_screen(screen)
    }

    /// For a delivered release, the host sets activate=false after dragging.
    pub fn release(&mut self, screen: Option<Point>, activate: bool) -> Option<Activation> {
        self.set_pointer(screen);
        self.externally_held = false;
        let pressed = self.pressed.take()?;
        let cursor = screen.filter(|_| activate)?;
        let frame = self.current_input_frame()?;
        if Press::from(frame.hit_screen(cursor)?) != pressed {
            return None;
        }

        let active = self.active.as_mut()?;
        match pressed {
            Press::Hub => {
                let open = active.motion.open();
                active.motion.set_open(!open);
                Some(Activation::Hub)
            }
            Press::Slot(id) => {
                let slot = active.slots.iter().find(|slot| slot.id == id)?;
                match &mut active.motion {
                    Motion::Cluster(_) => active.click = Some((id.clone(), 0.0)),
                    Motion::EightWay(state) => state.slot_pressed(&id),
                }
                let Some(binding_id) = slot.binding_id.clone() else {
                    return Some(Activation::Empty { slot_id: id });
                };
                self.ticket = self.ticket.wrapping_add(1);
                self.pending_launch = Some(self.ticket);
                Some(Activation::Launch(LaunchRequest {
                    monitor_id: active.monitor_id.clone(),
                    slot_id: id,
                    binding_id,
                    ticket: self.ticket,
                }))
            }
        }
    }

    /// Report that the normal launch pipeline accepted this activation.
    /// A wrong/stale response or a duplicate delivery has no effect.
    pub fn launch_accepted(&mut self, request: &LaunchRequest) -> bool {
        let Some(active) = self.active.as_mut() else {
            return false;
        };
        if self.pending_launch != Some(request.ticket)
            || request.monitor_id != active.monitor_id
            || !active.slots.iter().any(|slot| {
                slot.id == request.slot_id && slot.binding_id.as_ref() == Some(&request.binding_id)
            })
        {
            return false;
        }
        self.pending_launch = None;
        if active.open_before_summon.is_none() {
            if let Motion::EightWay(state) = &mut active.motion {
                state.application_opened();
            }
        }
        true
    }

    /// Toggle the transient F27 target. The host owns native raise/restore and
    /// calls this only for the selected dock. Re-read profile and pointer on exit.
    pub fn set_summoned(&mut self, summoned: bool) {
        let Some(active) = self.active.as_mut().filter(|active| active.enabled) else {
            return;
        };
        let desired = if summoned {
            if active.open_before_summon.is_some() {
                return;
            }
            active.open_before_summon = Some(active.motion.open());
            true
        } else {
            let Some(previous) = active.open_before_summon.take() else {
                return;
            };
            previous
        };
        if let Motion::EightWay(state) = &mut active.motion {
            state.cancel_pending_collapse();
        }
        active.motion.set_open(desired);
        self.profile_revision = self.profile_revision.wrapping_add(1);
        self.ticket = self.ticket.wrapping_add(1);
        self.pending_launch = None;
        self.cancel_interaction();
    }

    pub fn wants_frame(&self) -> bool {
        let Some(active) = self.active.as_ref().filter(|active| active.enabled) else {
            return false;
        };
        let (hover, inside) = self.pointer_state();
        let follow_hub = (active.hub_alpha - hub_target(&active.raw, hover.as_ref())).abs()
            >= CONVERGE_THRESHOLD;
        follow_hub
            || match &active.motion {
                Motion::Cluster(state) => {
                    active.click.is_some()
                        || state.wants_frame(inside, self.held())
                        || active.slots.iter().any(|slot| {
                            !samples_settled(
                                slot.sample,
                                active.slot_target(
                                    matches!(&hover, Some(Press::Slot(id)) if *id == slot.id),
                                ),
                            )
                        })
                }
                Motion::EightWay(state) => {
                    let slots = layout_slots(&active.slots);
                    state.wants_frame(&slots, active.hover_hit(hover.as_ref()))
                }
            }
    }

    pub fn advance(&mut self, dt: f64) {
        let (hover, inside) = self.pointer_state();
        let held = self.held();
        let Some(active) = self.active.as_mut().filter(|active| active.enabled) else {
            return;
        };
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let follow = hover_follow_t(active.raw.anim_speed, active.raw.hover_smoothness, dt);
        active.hub_alpha = lerp_with_threshold(
            active.hub_alpha,
            hub_target(&active.raw, hover.as_ref()),
            follow,
            CONVERGE_THRESHOLD,
        );
        match &mut active.motion {
            Motion::Cluster(_) => {
                let changed = active.update_cluster_samples(hover.as_ref(), dt);
                if let Motion::Cluster(state) = &mut active.motion {
                    state.advance(
                        dt,
                        active.slots.len(),
                        inside,
                        held,
                        !(changed || active.click.is_some()),
                    );
                }
                if let Some((_, elapsed_ms)) = &mut active.click {
                    *elapsed_ms += dt * 1000.0;
                    if click_scale_from_elapsed(
                        *elapsed_ms,
                        active.raw.click_anim_duration,
                        active.raw.click_anim_scale,
                    )
                    .1
                    {
                        active.click = None;
                    }
                }
            }
            Motion::EightWay(state) => {
                let slots = layout_slots(&active.slots);
                let hit = match &hover {
                    Some(Press::Hub) => Some(Hit::Hub),
                    Some(Press::Slot(id)) => active
                        .slots
                        .iter()
                        .position(|slot| slot.id == *id)
                        .map(|display_index| Hit::Slot { id, display_index }),
                    None => None,
                };
                state.advance(dt, &slots, hit);
            }
        }
    }

    /// Produce a candidate. Submit its region first, then accept the exact
    /// candidate before painting/routing input. A later proposal supersedes it.
    pub fn prepare_frame(
        &mut self,
        placement: CenterPlacement,
        progress: f64,
    ) -> Option<CenterFrame> {
        let (work, clip) = placement.work()?;
        let active = self.active.as_ref()?;
        self.ticket = self.ticket.wrapping_add(1);
        let ticket = self.ticket;
        let (x, y) = normalized_to_scene(active.anchor.x, active.anchor.y, placement.monitor);
        let anchor = Point::new(x, y);
        let dock = DockParams::from_raw(active.raw, placement.monitor);
        let slots = layout_slots(&active.slots);
        let hovered = self.pointer_state().0;
        let hit = active.hover_hit(hovered.as_ref());
        let progress = if !active.enabled {
            0.0
        } else if active.open_before_summon.is_some() {
            1.0
        } else {
            progress
        };
        let base_size = dock.base_render_size();
        let scene = match &active.motion {
            Motion::Cluster(state) => {
                let samples: Vec<_> = active
                    .slots
                    .iter()
                    .map(|slot| {
                        let click_scale = active
                            .click
                            .as_ref()
                            .filter(|(id, _)| *id == slot.id)
                            .map(|(_, ms)| {
                                click_scale_from_elapsed(
                                    *ms,
                                    dock.click_anim_duration,
                                    dock.click_anim_scale,
                                )
                                .0
                            })
                            .unwrap_or(1.0);
                        cluster::SlotAppearance {
                            size: base_size * slot.sample.size_ratio,
                            opacity: slot.sample.opacity,
                            click_scale,
                        }
                    })
                    .collect();
                cluster::frame(
                    state,
                    anchor,
                    work,
                    &slots,
                    cluster::Config {
                        base_size,
                        hover_size: dock.hover_render_size(),
                        base_alpha: dock.base_alpha,
                        hover_alpha: dock.hover_alpha,
                        mask_fraction: active.mask_fraction,
                        corner_ratio: active.corner_ratio,
                        click_peak: dock.click_anim_scale,
                        progress,
                        hovered: hit,
                        hub_alpha: Some(active.hub_alpha),
                        sampled: &samples,
                    },
                )
            }
            Motion::EightWay(state) => eightway::frame(
                state,
                anchor,
                work,
                &slots,
                eightway::Config {
                    overall_scale: dock.overall_scale,
                    base_alpha: dock.base_alpha,
                    hover_alpha: dock.hover_alpha,
                    progress,
                    hovered: hit,
                    hub_alpha: Some(active.hub_alpha),
                },
            ),
        };
        let hub = CenterHubFrame {
            visual: placement.scene_to_client(scene.hub.visual),
            capture: placement.scene_to_client(scene.hub.capture),
            opacity: scene.hub.opacity,
            logo_ratio: scene.hub.logo_ratio,
        };
        let slots = scene
            .slots
            .iter()
            .zip(&active.slots)
            .map(|(glyph, slot)| CenterSlotFrame {
                id: slot.id.clone(),
                binding_id: slot.binding_id.clone(),
                display_index: glyph.display_index,
                visual: placement.scene_to_client(glyph.visual),
                capture: placement.scene_to_client(glyph.capture),
                opacity: glyph.opacity,
            })
            .collect::<Vec<_>>();
        let mut contours = Vec::with_capacity(slots.len() + 1);
        if !clip.is_empty() {
            contours.extend(
                slots
                    .iter()
                    .filter(|slot| slot.is_visible())
                    .map(|slot| slot.capture.contour()),
            );
            if hub.is_visible() {
                contours.push(hub.capture.contour());
            }
            contours.retain(|points| touches_clip(points, clip));
        }
        let region = CenterRegion { clip, contours };
        let region_revision = self
            .presented
            .as_ref()
            .filter(|prior| prior.generation == placement.generation && prior.region == region)
            .map(|prior| prior.region_revision)
            .unwrap_or(ticket);
        Some(CenterFrame {
            style: active.motion.style(),
            generation: placement.generation,
            region_revision,
            region,
            slots,
            hub,
            fits: scene.fits,
            placement,
            observation_radius: scene.observation_radius * scene_to_pixel_scale(placement.monitor),
            profile_revision: self.profile_revision,
            ticket,
        })
    }

    /// Check the frame ticket before invoking the native transaction. On
    /// error or stale input the previous presentation remains authoritative.
    pub fn submit_frame<E>(
        &mut self,
        frame: CenterFrame,
        apply_region: impl FnOnce(&CenterFrame) -> Result<(), E>,
    ) -> Result<bool, E> {
        if frame.ticket != self.ticket {
            return Ok(false);
        }
        apply_region(&frame)?;
        self.presented = Some(frame);
        Ok(true)
    }

    /// Accept a snapshot after an already-completed synchronous transaction.
    pub fn accept_frame(&mut self, frame: CenterFrame) -> bool {
        if frame.ticket != self.ticket {
            return false;
        }
        self.presented = Some(frame);
        true
    }

    fn held(&self) -> bool {
        self.pressed.is_some() || self.externally_held
    }

    fn pointer_state(&self) -> (Option<Press>, bool) {
        let Some((frame, pointer)) = self.current_input_frame().zip(self.pointer) else {
            return (None, false);
        };
        (
            frame.hit_screen(pointer).map(Press::from),
            frame.observes_screen(pointer),
        )
    }

    fn current_input_frame(&self) -> Option<&CenterFrame> {
        let active = self.active.as_ref().filter(|active| active.enabled)?;
        self.presented.as_ref().filter(|frame| {
            frame.style == active.motion.style() && frame.profile_revision == self.profile_revision
        })
    }
}

fn hub_target(raw: &RawParams, hover: Option<&Press>) -> f64 {
    if hover == Some(&Press::Hub) {
        raw.hover_alpha
    } else {
        raw.base_alpha
    }
}

fn layout_slots(slots: &[ProfileSlot]) -> Vec<Slot<'_>> {
    slots
        .iter()
        .map(|slot| Slot {
            id: &slot.id,
            empty: slot.binding_id.is_none(),
        })
        .collect()
}

fn touches_clip(points: &[(i32, i32)], clip: PxRect) -> bool {
    points.len() >= 3
        && points.iter().any(|point| point.0 > clip.left)
        && points.iter().any(|point| point.0 < clip.right)
        && points.iter().any(|point| point.1 > clip.top)
        && points.iter().any(|point| point.1 < clip.bottom)
}
