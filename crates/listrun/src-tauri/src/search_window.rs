use crate::popup::Rect;

/// Preserve the window's anchor while expanding, and stay in the monitor's
/// work area (including negative coordinates and Windows/UI scaling).
pub fn placement(rows: usize, settings: bool, scale: f64, area: Rect, x: i32, y: i32) -> Rect {
    let height = if settings {
        640
    } else {
        (180 + rows.min(12) * 32).max(280)
    };
    let margin = (8.0 * scale).round() as i32;
    let width = ((720.0 * scale).round() as i32).min((area.width() - margin * 2).max(1));
    let height = ((height as f64 * scale).round() as i32).min((area.height() - margin * 2).max(1));
    let left = x.clamp(
        area.left + margin,
        (area.right - margin - width).max(area.left + margin),
    );
    let top = y.clamp(
        area.top + margin,
        (area.bottom - margin - height).max(area.top + margin),
    );
    Rect::new(left, top, left + width, top + height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_results_fit_small_scaled_monitors_and_keep_keyboard_window_on_screen() {
        let area = Rect::new(-1280, 0, 0, 720);
        let expanded = placement(50, false, 2.0, area, -720, 600);
        assert!(expanded.left >= area.left && expanded.right <= area.right);
        assert!(expanded.top >= area.top && expanded.bottom <= area.bottom);
        assert_eq!(expanded.width(), 1248);
        assert_eq!(expanded.height(), 688);
        let area = Rect::new(0, 0, 1920, 1040);
        let small = placement(0, false, 1.0, area, 200, 100);
        let expanded = placement(50, false, 1.0, area, 200, 100);
        assert_eq!((expanded.left, expanded.top), (small.left, small.top));
        assert!(expanded.height() > small.height());
    }
}
