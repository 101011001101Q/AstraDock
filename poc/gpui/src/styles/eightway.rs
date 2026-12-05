//! F29 design geometry and independent position, angle and press channels.

use std::{collections::BTreeMap, f64::consts::FRAC_PI_2};

use super::{
    finite_or, fraction, slot_hovered, Frame, Glyph, Hit, Hub, Point, Shape, Slot, SlotGlyph,
    WorkArea,
};

pub const MAX_ITEMS: usize = 8;
const POSITIONS: [Point; MAX_ITEMS] = [
    Point::new(-330.0, 0.0),
    Point::new(-330.0, 320.0),
    Point::new(0.0, 320.0),
    Point::new(330.0, 320.0),
    Point::new(330.0, 0.0),
    Point::new(330.0, -320.0),
    Point::new(0.0, -320.0),
    Point::new(-330.0, -320.0),
];
const DESIGN_TO_SCENE: f64 = 1440.0 / 2160.0;
const TILE_SIDE: f64 = 200.0;
const CORNER_RATIO: f64 = 0.25;
const HUB_SIDE: f64 = 350.0;
const HUB_HIT_SIDE: f64 = 364.0;
const HUB_LOGO_RATIO: f64 = 0.593;
const STAGGER: f64 = 0.03;
const SPEED: f64 = 10.0;
const COLLAPSE_DELAY_MS: f64 = 400.0;
const PRESS_DELAY: f64 = 0.15;
const COLLAPSED_ANGLE: f64 = -FRAC_PI_2;
const OPEN_ANGLE: f64 = 0.0;

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// The original design coordinates, before conversion to the current work area.
    pub origin: Point,
    /// Clockwise radians in screen/paint coordinates.
    pub angle: f64,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            origin: Point::ZERO,
            angle: COLLAPSED_ANGLE,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Tile {
    sample: Sample,
    origin_delay: Delay,
    angle_delay: Delay,
}

#[derive(Clone, Copy, Debug, Default)]
struct Delay {
    delaying: bool,
    elapsed: f64,
}

impl Delay {
    fn ready(&mut self, delay: f64, dt: f64, changed: bool) -> bool {
        if changed {
            self.delaying = delay > 0.0;
            self.elapsed = 0.0;
        }
        if self.delaying {
            self.elapsed += dt;
            self.delaying = self.elapsed < delay;
        }
        !self.delaying
    }
}

#[derive(Clone, Copy, Debug)]
struct Scale {
    value: f64,
    press_left: f64,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            value: 1.0,
            press_left: 0.0,
        }
    }
}

impl Scale {
    fn target(self, hovered: bool, hover_value: f64) -> f64 {
        if self.press_left > 1e-9 || !hovered {
            1.0
        } else {
            hover_value
        }
    }

    fn advance(&mut self, dt: f64, hovered: bool, hover_value: f64, speed: f64) {
        self.press_left = (self.press_left - dt).max(0.0);
        let target = self.target(hovered, hover_value);
        self.value += (target - self.value) * dt * speed;
        if (self.value - target).abs() < 0.0001 {
            self.value = target;
        }
    }

    fn moving(self, hovered: bool, hover_value: f64) -> bool {
        self.press_left > 1e-9 || (self.value - self.target(hovered, hover_value)).abs() >= 0.0001
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: bool,
    last_open: bool,
    collapse_left_ms: Option<f64>,
    tiles: [Tile; MAX_ITEMS],
    scales: BTreeMap<String, Scale>,
    hub_scale: Scale,
}

impl State {
    pub fn preview() -> Self {
        Self {
            open: true,
            last_open: true,
            tiles: POSITIONS.map(|origin| Tile {
                sample: Sample {
                    origin,
                    angle: OPEN_ANGLE,
                },
                ..Tile::default()
            }),
            ..Self::default()
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn sample(&self, index: usize) -> Option<Sample> {
        self.tiles.get(index).map(|tile| tile.sample)
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.hub_scale.press_left = PRESS_DELAY;
    }

    /// Call for a slot activation, keyed by the stable slot identity.
    pub fn slot_pressed(&mut self, id: &str) {
        self.scales.entry(id.to_owned()).or_default().press_left = PRESS_DELAY;
    }

    /// Only an application activation starts the automatic closing countdown.
    pub fn application_opened(&mut self) {
        self.collapse_left_ms = Some(COLLAPSE_DELAY_MS);
    }

    pub(super) fn cancel_pending_collapse(&mut self) {
        self.collapse_left_ms = None;
    }

    /// Use the host's frame delta in seconds for both original animation channels.
    pub fn advance(&mut self, dt: f64, slots: &[Slot<'_>], hovered: Option<Hit<'_>>) {
        let elapsed = finite_or(dt, 0.0).max(0.0);
        if let Some(left) = self.collapse_left_ms.as_mut() {
            *left -= elapsed * 1000.0;
            if *left <= 0.0 {
                self.collapse_left_ms = None;
                self.open = false;
            }
        }

        let changed = self.open != self.last_open;
        let amount = (SPEED * elapsed).min(1.0);
        for (index, (tile, position)) in self.tiles.iter_mut().zip(POSITIONS).enumerate() {
            let (target, angle) = targets(self.open, position);
            let origin_delay = index as f64 * STAGGER;
            let angle_delay = if index == 0 {
                0.0
            } else {
                origin_delay + STAGGER
            };
            if tile.origin_delay.ready(origin_delay, elapsed, changed) {
                let origin = &mut tile.sample.origin;
                origin.x += (target.x - origin.x) * amount;
                origin.y += (target.y - origin.y) * amount;
            }
            if tile.angle_delay.ready(angle_delay, elapsed, changed) {
                tile.sample.angle += (angle - tile.sample.angle) * amount;
            }
        }
        self.last_open = self.open;

        // The host samples the original scale script on a maximum 100 ms visual step.
        let visual_elapsed = elapsed.min(0.1);
        self.hub_scale
            .advance(visual_elapsed, hovered == Some(Hit::Hub), 1.05, 8.0);
        let shown = &slots[..slots.len().min(MAX_ITEMS)];
        self.scales
            .retain(|id, _| shown.iter().any(|slot| slot.id == id));
        for slot in shown {
            let is_hovered = slot_hovered(hovered, slot.id);
            if is_hovered || self.scales.contains_key(slot.id) {
                let scale = self.scales.entry(slot.id.to_owned()).or_default();
                scale.advance(visual_elapsed, is_hovered, 1.1, SPEED);
            }
        }
    }

    pub fn wants_frame(&self, slots: &[Slot<'_>], hovered: Option<Hit<'_>>) -> bool {
        self.open != self.last_open
            || self.collapse_left_ms.is_some()
            || self.hub_scale.moving(hovered == Some(Hit::Hub), 1.05)
            || slots.iter().take(MAX_ITEMS).any(|slot| {
                self.scale(slot.id)
                    .moving(slot_hovered(hovered, slot.id), 1.1)
            })
            || self.tiles.iter().zip(POSITIONS).any(|(tile, position)| {
                let (target, angle) = targets(self.open, position);
                (tile.sample.origin.x - target.x).abs() >= 0.05
                    || (tile.sample.origin.y - target.y).abs() >= 0.05
                    || (tile.sample.angle - angle).abs() >= 0.001
            })
    }

    fn scale(&self, id: &str) -> Scale {
        self.scales.get(id).copied().unwrap_or_default()
    }
}

fn targets(open: bool, position: Point) -> (Point, f64) {
    if open {
        (position, OPEN_ANGLE)
    } else {
        (Point::ZERO, COLLAPSED_ANGLE)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config<'a> {
    pub overall_scale: f64,
    pub base_alpha: f64,
    pub hover_alpha: f64,
    pub progress: f64,
    pub hovered: Option<Hit<'a>>,
    /// Optional standard opacity sample for the central button.
    pub hub_alpha: Option<f64>,
}

impl Default for Config<'_> {
    fn default() -> Self {
        Self {
            overall_scale: 1.0,
            base_alpha: 0.32,
            hover_alpha: 1.0,
            progress: 1.0,
            hovered: None,
            hub_alpha: None,
        }
    }
}

pub fn frame<'a>(
    state: &State,
    anchor: Point,
    work: WorkArea,
    slots: &[Slot<'a>],
    cfg: Config<'_>,
) -> Frame<'a> {
    let requested = finite_or(cfg.overall_scale, 1.0).max(0.01);
    let extent = state
        .tiles
        .iter()
        .map(|tile| (tile.sample.origin.distance(Point::ZERO) + TILE_SIDE / 2.0) * DESIGN_TO_SCENE)
        .fold(HUB_HIT_SIDE / 2.0 * DESIGN_TO_SCENE, f64::max);
    let (center, scale) = work.fit(anchor, extent, requested);
    let unit = DESIGN_TO_SCENE * scale;
    let progress = fraction(cfg.progress, 1.0);
    let hub_alpha = super::alpha(
        cfg.hub_alpha,
        cfg.hovered == Some(Hit::Hub),
        cfg.base_alpha,
        cfg.hover_alpha,
    );
    let hub_capture = Glyph {
        center,
        side: HUB_HIT_SIDE * unit * state.hub_scale.value,
        shape: rounded_square(0.0),
    };
    let hub = Hub {
        visual: Glyph {
            side: HUB_SIDE * unit * state.hub_scale.value,
            ..hub_capture
        },
        capture: hub_capture,
        opacity: hub_alpha * progress,
        logo_ratio: HUB_LOGO_RATIO,
    };
    let mut observation_radius: f64 = hub.capture.outer_radius();
    let slots = slots
        .iter()
        .zip(&state.tiles)
        .zip(POSITIONS)
        .enumerate()
        .map(|(index, ((slot, tile), position))| {
            let reveal = (tile.sample.origin.distance(Point::ZERO)
                / position.distance(Point::ZERO))
            .min(1.0);
            let opacity = super::alpha(
                None,
                slot_hovered(cfg.hovered, slot.id),
                cfg.base_alpha,
                cfg.hover_alpha,
            ) * reveal
                * progress;
            let glyph = Glyph {
                center: center.offset(tile.sample.origin, unit),
                side: TILE_SIDE * unit * state.scale(slot.id).value,
                shape: rounded_square(tile.sample.angle),
            };
            let item = SlotGlyph {
                id: slot.id,
                display_index: index,
                empty: slot.empty,
                slot_side: glyph.side,
                visual: glyph,
                capture: glyph,
                opacity,
            };
            if item.is_visible() {
                observation_radius =
                    observation_radius.max(center.distance(glyph.center) + glyph.outer_radius());
            }
            item
        })
        .collect();

    Frame {
        hub,
        slots,
        fits: scale >= requested,
        observation_radius,
    }
}

fn rounded_square(screen_rotation: f64) -> Shape {
    Shape::RoundedSquare {
        corner_ratio: CORNER_RATIO,
        screen_rotation,
    }
}
