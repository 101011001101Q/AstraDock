//! F28 reference layout, entrance and rotation.

use std::f64::consts::TAU;

use super::{
    finite_or, fraction, slot_hovered, Frame, Glyph, Hit, Hub, Point, Shape, Slot, SlotGlyph,
    WorkArea,
};

pub const MAX_ITEMS: usize = 7;
const REFERENCE: [(Point, f64); MAX_ITEMS] = [
    (Point::new(-29.0, 97.0), 56.0),
    (Point::new(82.0, 67.0), 48.0),
    (Point::new(96.0, 14.0), 72.0),
    (Point::new(53.0, -86.0), 60.0),
    (Point::new(-63.0, -70.0), 42.0),
    (Point::new(-88.0, -64.0), 20.0),
    (Point::new(-93.0, 1.0), 72.0),
];
const HUB_DIAMETER: f64 = 88.0;
const HUB_LOGO_RATIO: f64 = 0.51;
const RING_FRACTION: f64 = 328.0 / 360.0;
const FIRST_MS: f64 = 180.0;
const STAGGER_MS: f64 = 45.0;
const ENTRY_MS: f64 = 520.0;
const HUB_MS: f64 = 420.0;
const COLLAPSE_MS: f64 = 520.0;
const SPIN_WAIT_MS: f64 = 800.0;
const REVOLUTION_MS: f64 = 48_000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Collapsed,
    Expanding,
    Expanded,
    Collapsing,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    phase: Phase,
    entry_ms: f64,
    hub_ms: f64,
    spin_wait_ms: f64,
    rotation: f64,
}

impl State {
    pub fn preview(count: usize) -> Self {
        Self {
            phase: Phase::Expanded,
            entry_ms: total_ms(count),
            hub_ms: HUB_MS,
            ..Self::default()
        }
    }

    pub fn phase(self) -> Phase {
        self.phase
    }

    pub fn rotation(self) -> f64 {
        self.rotation
    }

    pub fn toggle(&mut self) {
        self.phase = match self.phase {
            Phase::Collapsed | Phase::Collapsing => Phase::Expanding,
            Phase::Expanded | Phase::Expanding => Phase::Collapsing,
        };
        self.spin_wait_ms = 0.0;
    }

    /// Feed the same elapsed time and pointer observation as the host uses for
    /// the rest of its presentation. Holding a gesture pauses rotation immediately.
    pub fn advance(
        &mut self,
        dt: f64,
        count: usize,
        pointer_inside: bool,
        held: bool,
        presented_settled: bool,
    ) {
        let elapsed_ms = finite_or(dt * 1000.0, 0.0).max(0.0);
        let total = total_ms(count);
        self.hub_ms = (self.hub_ms + elapsed_ms).min(HUB_MS);
        match self.phase {
            Phase::Expanding => {
                self.entry_ms = (self.entry_ms + elapsed_ms).min(total);
                if self.entry_ms >= total {
                    self.phase = Phase::Expanded;
                }
            }
            Phase::Collapsing => {
                self.entry_ms = (self.entry_ms - elapsed_ms * total / COLLAPSE_MS).max(0.0);
                if self.entry_ms == 0.0 {
                    self.phase = Phase::Collapsed;
                }
            }
            Phase::Expanded if presented_settled || self.spin_wait_ms >= SPIN_WAIT_MS => {
                let remaining = SPIN_WAIT_MS - self.spin_wait_ms;
                self.spin_wait_ms = (self.spin_wait_ms + elapsed_ms).min(SPIN_WAIT_MS);
                if !pointer_inside && !held && elapsed_ms > remaining {
                    self.rotation = (self.rotation
                        - (elapsed_ms - remaining) * TAU / REVOLUTION_MS)
                        .rem_euclid(TAU);
                }
            }
            _ => {}
        }
    }

    pub fn wants_frame(self, pointer_inside: bool, held: bool) -> bool {
        self.hub_ms < HUB_MS
            || matches!(self.phase, Phase::Expanding | Phase::Collapsing)
            || (self.phase == Phase::Expanded && !pointer_inside && !held)
    }

    fn reveal(self, index: usize) -> f64 {
        match self.phase {
            Phase::Expanded => 1.0,
            Phase::Collapsed => 0.0,
            _ => ease((self.entry_ms - FIRST_MS - index as f64 * STAGGER_MS) / ENTRY_MS),
        }
    }
}

/// Optional per-slot values already sampled by the standard presentation.
#[derive(Clone, Copy, Debug)]
pub struct SlotAppearance {
    pub size: f64,
    pub opacity: f64,
    pub click_scale: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Config<'a> {
    /// Sizes of the corresponding standard slot before its mask.
    pub base_size: f64,
    pub hover_size: f64,
    pub base_alpha: f64,
    pub hover_alpha: f64,
    pub mask_fraction: f64,
    pub corner_ratio: f64,
    pub click_peak: f64,
    pub progress: f64,
    pub hovered: Option<Hit<'a>>,
    /// Optional standard opacity sample for the central button.
    pub hub_alpha: Option<f64>,
    /// Indexed by display order. When present, size and alpha supersede the
    /// unsmoothed settings targets for that slot.
    pub sampled: &'a [SlotAppearance],
}

impl Default for Config<'_> {
    fn default() -> Self {
        Self {
            base_size: 108.0,
            hover_size: 126.0,
            base_alpha: 0.32,
            hover_alpha: 1.0,
            mask_fraction: 1.0,
            corner_ratio: 0.5,
            click_peak: 1.0,
            progress: 1.0,
            hovered: None,
            hub_alpha: None,
            sampled: &[],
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
    let count = slots.len().min(MAX_ITEMS);
    let base = finite_or(cfg.base_size, 108.0).max(0.0);
    let unit = base * (2.0 / 72.0);
    let hover = finite_or(cfg.hover_size, base).max(0.0);
    let hover_ratio = if base > 0.0 { hover / base } else { 1.0 };
    let selected_extent = REFERENCE[..count]
        .iter()
        .map(|(position, diameter)| position.distance(Point::ZERO) + diameter / 2.0)
        .fold(HUB_DIAMETER / 2.0, f64::max);
    let reserve = hover_ratio.max(1.0) * 1.1 * finite_or(cfg.click_peak, 1.0).max(1.0);
    let extent = (selected_extent * unit * reserve).max(f64::EPSILON);
    let (center, scale) = work.fit(anchor, extent, 1.0);
    let unit = scale * unit;
    let progress = fraction(cfg.progress, 1.0);
    let hub_entry = ease(state.hub_ms / HUB_MS);
    let hub_capture = Glyph {
        center,
        side: HUB_DIAMETER * unit * (0.6 + 0.4 * hub_entry),
        shape: Shape::Circle,
    };
    let hub_alpha = super::alpha(
        cfg.hub_alpha,
        cfg.hovered == Some(Hit::Hub),
        cfg.base_alpha,
        cfg.hover_alpha,
    );
    let hub = Hub {
        visual: hub_capture,
        capture: hub_capture,
        opacity: hub_entry.min(1.0) * progress * hub_alpha,
        logo_ratio: HUB_LOGO_RATIO,
    };
    let mask_fraction = if cfg.mask_fraction > 0.0 {
        fraction(cfg.mask_fraction, 1.0)
    } else {
        1.0
    };
    let corner_ratio = finite_or(cfg.corner_ratio, 0.5).clamp(0.0, 0.5);
    let (sin, cos) = state.rotation.sin_cos();
    let mut observation_radius = hub.capture.side / 2.0;
    let slots = slots[..count]
        .iter()
        .zip(REFERENCE)
        .enumerate()
        .map(|(index, (slot, (offset, diameter)))| {
            let reveal = state.reveal(index);
            let hovered = slot_hovered(cfg.hovered, slot.id);
            let mut size_ratio = if hovered { hover_ratio } else { 1.0 };
            let mut opacity = if hovered {
                cfg.hover_alpha
            } else {
                cfg.base_alpha
            };
            if let Some(sample) = cfg.sampled.get(index) {
                if base > 0.0 {
                    size_ratio = finite_or(sample.size, base).max(0.0) / base;
                }
                size_ratio *= finite_or(sample.click_scale, 1.0).max(0.0);
                opacity = sample.opacity;
            }
            let slot_side = diameter * unit * (0.3 + 0.7 * reveal) * size_ratio;
            let opacity = fraction(opacity, 1.0) * reveal.min(1.0) * progress;
            let delta = Point::new(
                offset.x * cos - offset.y * sin,
                offset.x * sin + offset.y * cos,
            );
            let glyph = Glyph {
                center: center.offset(delta, unit * reveal),
                side: slot_side
                    * if slot.empty {
                        RING_FRACTION
                    } else {
                        mask_fraction
                    },
                shape: if slot.empty || corner_ratio == 0.5 {
                    Shape::Circle
                } else {
                    Shape::RoundedSquare {
                        corner_ratio,
                        screen_rotation: 0.0,
                    }
                },
            };
            let item = SlotGlyph {
                id: slot.id,
                display_index: index,
                empty: slot.empty,
                slot_side,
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
        fits: scale >= 1.0,
        observation_radius,
    }
}

fn total_ms(count: usize) -> f64 {
    let count = count.min(MAX_ITEMS);
    if count == 0 {
        HUB_MS
    } else {
        FIRST_MS + (count - 1) as f64 * STAGGER_MS + ENTRY_MS
    }
}

/// Sample the original CSS cubic-bezier(.34, 1.56, .64, 1), including overshoot.
fn ease(elapsed: f64) -> f64 {
    let x = elapsed.clamp(0.0, 1.0);
    if x == 0.0 || x == 1.0 {
        return x;
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..52 {
        let u = (low + high) / 2.0;
        let v = 1.0 - u;
        let sample = 3.0 * v * v * u * 0.34 + 3.0 * v * u * u * 0.64 + u * u * u;
        if sample < x {
            low = u;
        } else {
            high = u;
        }
    }
    let u = (low + high) / 2.0;
    let v = 1.0 - u;
    3.0 * v * v * u * 1.56 + 3.0 * v * u * u + u * u * u
}
