use super::reorder::DRAG_THRESHOLD_PX;

/// A finger on a slot can pan until the reorder gesture starts.
#[derive(Debug)]
pub struct TouchPan {
    origin: (f32, f32),
    last_y: f32,
    scrolling: bool,
}

impl TouchPan {
    pub fn new(origin: (f32, f32)) -> Self {
        Self { origin, last_y: origin.1, scrolling: false }
    }

    pub fn scrolling(&self) -> bool {
        self.scrolling
    }

    /// A falling Y offset pans the content up. The first delta includes the
    /// motion within the threshold so the page stays under the finger.
    pub fn advance(&mut self, point: (f32, f32), reordering: bool) -> Option<f32> {
        if reordering {
            return None;
        }
        if !self.scrolling {
            let distance = (point.0 - self.origin.0).hypot(point.1 - self.origin.1);
            if distance <= DRAG_THRESHOLD_PX {
                return None;
            }
            self.scrolling = true;
        }
        let dy = point.1 - self.last_y;
        self.last_y = point.1;
        Some(dy)
    }
}
