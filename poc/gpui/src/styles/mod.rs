//! Pure scene-space geometry for the two central styles.
//! Coordinates use a 1440-unit reference height with positive Y pointing up.
//! The host supplies timing, configuration, pointer state and display-ordered slots.

pub mod cluster;
pub mod eightway;
pub mod preview;
pub mod preview_paint;
pub mod runtime;
#[cfg(windows)]
pub mod windows_region;

/// Product acceptance builds currently expose only the standard Dock.
pub const PRODUCT_DOCK_STYLE: &str = "original";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn distance(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    fn offset(self, offset: Self, scale: f64) -> Self {
        Self::new(self.x + offset.x * scale, self.y + offset.y * scale)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkArea {
    pub left: f64,
    pub right: f64,
    pub bottom: f64,
    pub top: f64,
}

impl WorkArea {
    fn fit(self, anchor: Point, extent: f64, requested_scale: f64) -> (Point, f64) {
        fn axis(anchor: f64, start: f64, end: f64, inset: f64) -> f64 {
            let middle = (start + end) / 2.0;
            if start + inset >= end - inset {
                middle
            } else {
                finite_or(anchor, middle).clamp(start + inset, end - inset)
            }
        }

        let scale = requested_scale
            .min((self.right - self.left).max(0.0) / (2.0 * extent))
            .min((self.top - self.bottom).max(0.0) / (2.0 * extent));
        let inset = scale * extent;
        let center = Point::new(
            axis(anchor.x, self.left, self.right, inset),
            axis(anchor.y, self.bottom, self.top, inset),
        );
        (center, scale)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Circle,
    RoundedSquare {
        /// Radius as a fraction of the entire side.
        corner_ratio: f64,
        /// Clockwise radians in screen/paint coordinates (positive Y down).
        screen_rotation: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub center: Point,
    pub side: f64,
    pub shape: Shape,
}

impl Glyph {
    pub fn contains(self, point: Point) -> bool {
        if !self.side.is_finite()
            || self.side <= 0.0
            || !point.x.is_finite()
            || !point.y.is_finite()
        {
            return false;
        }
        let half = self.side / 2.0;
        let dx = point.x - self.center.x;
        let dy = point.y - self.center.y;
        match self.shape {
            Shape::Circle => dx.hypot(dy) <= half,
            Shape::RoundedSquare {
                corner_ratio,
                screen_rotation,
            } => {
                let (sin, cos) = screen_rotation.sin_cos();
                let radius = self.side * corner_ratio.clamp(0.0, 0.5);
                let inner = half - radius;
                // Undo the clockwise screen rotation in the Y-up scene.
                let qx = (dx * cos - dy * sin).abs() - inner;
                let qy = (dx * sin + dy * cos).abs() - inner;
                qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) <= radius
            }
        }
    }

    fn outer_radius(self) -> f64 {
        let half = self.side / 2.0;
        match self.shape {
            Shape::Circle => half,
            Shape::RoundedSquare { corner_ratio, .. } => {
                let radius = self.side * corner_ratio;
                let inner = half - radius;
                inner.hypot(inner) + radius
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot<'a> {
    pub id: &'a str,
    pub empty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit<'a> {
    Hub,
    Slot { id: &'a str, display_index: usize },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotGlyph<'a> {
    pub id: &'a str,
    /// Zero-based index in the caller's current display order.
    pub display_index: usize,
    pub empty: bool,
    /// Full presentation side before the mask or placeholder texture inset.
    pub slot_side: f64,
    pub visual: Glyph,
    pub capture: Glyph,
    pub opacity: f64,
}

impl SlotGlyph<'_> {
    pub fn is_visible(&self) -> bool {
        self.opacity > 0.01 && self.visual.side > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hub {
    pub visual: Glyph,
    pub capture: Glyph,
    pub opacity: f64,
    pub logo_ratio: f64,
}

#[derive(Debug, PartialEq)]
pub struct Frame<'a> {
    pub hub: Hub,
    /// Paint in this order with the hub above all slots.
    pub slots: Vec<SlotGlyph<'a>>,
    pub fits: bool,
    /// Pointer observation only. Use the capture glyphs for routing input.
    pub observation_radius: f64,
}

impl Hub {
    pub fn is_visible(self) -> bool {
        self.opacity > 0.01 && self.visual.side > 0.0
    }
}

impl<'a> Frame<'a> {
    pub fn hit(&self, point: Point) -> Option<Hit<'a>> {
        if self.hub.is_visible() && self.hub.capture.contains(point) {
            return Some(Hit::Hub);
        }
        self.slots
            .iter()
            .rev()
            .find(|slot| slot.is_visible() && slot.capture.contains(point))
            .map(|slot| Hit::Slot {
                id: slot.id,
                display_index: slot.display_index,
            })
    }

    pub fn observes(&self, point: Point) -> bool {
        self.hub.is_visible() && point.distance(self.hub.capture.center) <= self.observation_radius
    }
}

fn finite_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

fn fraction(value: f64, fallback: f64) -> f64 {
    finite_or(value, fallback).clamp(0.0, 1.0)
}

fn slot_hovered(hovered: Option<Hit<'_>>, id: &str) -> bool {
    matches!(hovered, Some(Hit::Slot { id: hovered_id, .. }) if hovered_id == id)
}

fn alpha(sample: Option<f64>, hovered: bool, base_alpha: f64, hover_alpha: f64) -> f64 {
    let target = if hovered { hover_alpha } else { base_alpha };
    fraction(sample.unwrap_or(target), 1.0)
}
