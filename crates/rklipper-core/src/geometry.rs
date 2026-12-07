//! Popup placement math.
//!
//! Pure geometry with no windowing-system dependencies, so the popup never
//! renders off-screen even when the mouse sits near a monitor edge.

/// A monitor's rectangle in global (screen) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

impl MonitorRect {
    /// Convenience constructor.
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Position a `popup_w` x `popup_h` popup near the cursor, clamped to the
/// monitor rectangle so it never spills off-screen.
///
/// The popup is anchored with its top-left corner at the cursor (Klipper
/// behaviour). If it would cross the right or bottom edge of the monitor it
/// is shifted back; if the monitor is smaller than the popup the popup is
/// pinned to the monitor's top-left corner.
pub fn clamp_to_monitor(
    cursor_x: i32,
    cursor_y: i32,
    popup_w: i32,
    popup_h: i32,
    mon: MonitorRect,
) -> (i32, i32) {
    let right = mon.x + mon.width;
    let bottom = mon.y + mon.height;

    let mut x = cursor_x;
    let mut y = cursor_y;

    if x + popup_w > right {
        x = right - popup_w;
    }
    if y + popup_h > bottom {
        y = bottom - popup_h;
    }
    if x < mon.x {
        x = mon.x;
    }
    if y < mon.y {
        y = mon.y;
    }

    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1920x1080 primary monitor at origin.
    const MON: MonitorRect = MonitorRect::new(0, 0, 1920, 1080);

    #[test]
    fn fits_without_clamping() {
        assert_eq!(clamp_to_monitor(500, 500, 400, 300, MON), (500, 500));
    }

    #[test]
    fn clamps_at_right_edge() {
        // 100px of the popup would spill past x=1920.
        assert_eq!(clamp_to_monitor(1800, 100, 400, 300, MON), (1520, 100));
    }

    #[test]
    fn clamps_at_bottom_edge() {
        assert_eq!(clamp_to_monitor(100, 1000, 400, 300, MON), (100, 780));
    }

    #[test]
    fn clamps_at_bottom_right_corner() {
        assert_eq!(clamp_to_monitor(1900, 1070, 400, 300, MON), (1520, 780));
    }

    #[test]
    fn clamps_cursor_outside_right_of_monitor() {
        // Cursor beyond the monitor: popup hugs the right edge.
        assert_eq!(clamp_to_monitor(2000, 100, 400, 300, MON), (1520, 100));
    }

    #[test]
    fn clamps_cursor_outside_below_monitor() {
        assert_eq!(clamp_to_monitor(100, 2000, 400, 300, MON), (100, 780));
    }

    #[test]
    fn popup_larger_than_monitor_pins_to_top_left() {
        let small = MonitorRect::new(0, 0, 300, 200);
        assert_eq!(clamp_to_monitor(150, 100, 400, 300, small), (0, 0));
    }

    #[test]
    fn popup_exactly_monitor_sized_is_flush() {
        assert_eq!(clamp_to_monitor(10, 10, MON.width, MON.height, MON), (0, 0));
    }

    #[test]
    fn works_on_secondary_monitor_with_offset_origin() {
        // A 2560x1440 monitor to the right of a 1920px primary.
        let second = MonitorRect::new(1920, 0, 2560, 1440);
        // Fully visible: untouched.
        assert_eq!(clamp_to_monitor(3000, 500, 400, 300, second), (3000, 500));
        // Spilling into the primary monitor's space is still clamped to the
        // secondary monitor's bounds.
        assert_eq!(clamp_to_monitor(4400, 100, 400, 300, second), (4080, 100));
        assert_eq!(clamp_to_monitor(1800, 100, 400, 300, second), (1920, 100));
    }

    #[test]
    fn zero_size_popup_follows_cursor_within_bounds() {
        assert_eq!(clamp_to_monitor(1920, 1080, 0, 0, MON), (1920, 1080));
    }
}
