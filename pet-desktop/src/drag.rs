//! Pointer-drag bookkeeping for moving the pet window.
//!
//! Wayland pointer events use surface-local coordinates.  When the surface
//! follows the pointer, those coordinates stop changing even though the pointer
//! is still moving.  This state keeps one coordinate from before each move and
//! turns surface-local events into surface displacements.

/// A press only becomes a drag after the pointer has moved this many surface
/// units, so a normal click still cuddles/feeds the pet.
pub(crate) const DRAG_THRESHOLD: f64 = 4.0;

#[derive(Debug, Clone, Copy)]
pub(crate) struct DragState {
    start: (f64, f64),
    last: (f64, f64),
    moved: bool,
    pub(crate) press_ms: u64,
    pub(crate) serial: u32,
}

impl DragState {
    pub(crate) fn new(position: (f64, f64), press_ms: u64, serial: u32) -> Self {
        Self {
            start: position,
            last: position,
            moved: false,
            press_ms,
            serial,
        }
    }

    pub(crate) fn moved(&self) -> bool {
        self.moved
    }

    /// Convert a surface-local pointer position into a surface displacement.
    ///
    /// Returns `None` until the drag threshold is crossed, then the total
    /// displacement since the press.  While dragging, `last` is updated to the
    /// pointer position the surface would have *before* applying the returned
    /// movement, which keeps subsequent events correct even though the surface
    /// follows the cursor.
    pub(crate) fn motion(&mut self, position: (f64, f64)) -> Option<(f64, f64)> {
        if !self.moved {
            let delta = (position.0 - self.start.0, position.1 - self.start.1);
            if delta.0.hypot(delta.1) < DRAG_THRESHOLD {
                return None;
            }
            self.moved = true;
            self.last = (position.0 - delta.0, position.1 - delta.1);
            Some(delta)
        } else {
            let delta = (position.0 - self.last.0, position.1 - self.last.1);
            self.last = (position.0 - delta.0, position.1 - delta.1);
            Some(delta)
        }
    }

    /// Account for movement that was actually applied.  Clamping at a screen
    /// edge or sub-pixel rounding can make this differ from `requested`.
    pub(crate) fn record_applied(&mut self, requested: (f64, f64), applied: (f64, f64)) {
        self.last.0 += requested.0 - applied.0;
        self.last.1 += requested.1 - applied.1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_movements_stay_a_click() {
        let mut drag = DragState::new((100.0, 100.0), 1, 7);
        assert_eq!(drag.motion((102.0, 102.0)), None);
        assert_eq!(drag.motion((102.9, 101.2)), None);
        assert!(!drag.moved());
    }

    #[test]
    fn crossing_the_threshold_drags_by_the_total_distance() {
        let mut drag = DragState::new((100.0, 100.0), 1, 7);
        assert_eq!(drag.motion((103.0, 100.0)), None);
        assert_eq!(drag.motion((106.0, 100.0)), Some((6.0, 0.0)));
        assert!(drag.moved());
    }

    #[test]
    fn subsequent_motion_uses_surface_local_coordinates() {
        let mut drag = DragState::new((100.0, 100.0), 1, 7);
        assert_eq!(drag.motion((110.0, 100.0)), Some((10.0, 0.0)));

        // The surface moved with the pointer, so the next local event is back
        // near the original press position.  Another 10 units to the right
        // should still produce a 10-unit displacement.
        assert_eq!(drag.motion((100.0, 100.0)), Some((0.0, 0.0)));
        assert_eq!(drag.motion((110.0, 100.0)), Some((10.0, 0.0)));
    }

    #[test]
    fn clamped_movement_does_not_make_the_surface_lag_the_pointer() {
        let mut drag = DragState::new((100.0, 100.0), 1, 7);
        let requested = drag.motion((110.0, 100.0)).unwrap();
        drag.record_applied(requested, (5.0, 0.0));

        // Only five of the ten requested units were applied, so the pointer is
        // now five units further along in surface-local space.
        assert_eq!(drag.motion((105.0, 100.0)), Some((0.0, 0.0)));
        assert_eq!(drag.motion((111.0, 100.0)), Some((6.0, 0.0)));
    }
}
