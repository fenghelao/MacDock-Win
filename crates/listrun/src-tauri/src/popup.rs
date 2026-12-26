//! Placement of the M4.1 filter popup (pure) plus the Win32 facts it needs.
//!
//! Anchor fallback chain (design §3): focused element `BoundingRectangle` →
//! `GUITHREADINFO.rcCaret` → target window `GetWindowRect` → mouse position →
//! monitor centre. The first usable anchor on the target's monitor wins; the
//! popup opens below a small anchor and flips above it when the work area
//! has no room below, is placed in the upper third of a large anchor (a whole
//! list view or window), and is always clamped into the work area of
//! `MonitorFromWindow(target)`. Everything is in physical pixels at the
//! target's DPI (`GetDpiForWindow`).

use serde::Serialize;

/// Logical (96 DPI) popup size.
pub const POPUP_LOGICAL_SIZE: (u32, u32) = (560, 420);
/// Logical gap between an anchor and the popup.
const GAP: i32 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    fn is_valid(&self) -> bool {
        self.width() >= 0 && self.height() >= 0 && (self.width() > 0 || self.height() > 0)
    }

    fn intersects(&self, other: &Rect) -> bool {
        self.left <= other.right
            && other.left <= self.right
            && self.top <= other.bottom
            && other.top <= self.bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorSource {
    FocusedElement,
    Caret,
    TargetWindow,
    Cursor,
    MonitorCenter,
}

/// Everything known about where the user is looking, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Anchors {
    pub focused: Option<Rect>,
    pub caret: Option<Rect>,
    pub window: Option<Rect>,
    pub cursor: Option<(i32, i32)>,
    /// Work area of the target window's monitor.
    pub work_area: Rect,
    /// DPI of the target window (96 = 100 %).
    pub dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub source: AnchorSource,
    /// Opened above the anchor because there was no room below.
    pub flipped: bool,
}

/// Physical size of the popup at `dpi`.
pub fn physical_size(dpi: u32) -> (i32, i32) {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let scale = |logical: u32| (u64::from(logical) * u64::from(dpi)).div_ceil(96) as i32;
    (scale(POPUP_LOGICAL_SIZE.0), scale(POPUP_LOGICAL_SIZE.1))
}

/// First usable anchor of the chain (it must touch the work area).
pub fn choose_anchor(anchors: &Anchors) -> (AnchorSource, Rect) {
    let work = anchors.work_area;
    let usable = |rect: &Rect| rect.is_valid() && rect.intersects(&work);
    let chain = [
        (AnchorSource::FocusedElement, anchors.focused),
        (AnchorSource::Caret, anchors.caret),
        (AnchorSource::TargetWindow, anchors.window),
        (
            AnchorSource::Cursor,
            anchors.cursor.map(|(x, y)| Rect::new(x, y, x + 1, y + 1)),
        ),
    ];
    chain
        .into_iter()
        .find_map(|(source, rect)| rect.filter(usable).map(|rect| (source, rect)))
        .unwrap_or_else(|| {
            let x = work.left + work.width() / 2;
            let y = work.top + work.height() / 2;
            (AnchorSource::MonitorCenter, Rect::new(x, y, x, y))
        })
}

/// Computes where the popup goes.
pub fn place(anchors: &Anchors) -> Placement {
    let work = anchors.work_area;
    let (source, anchor) = choose_anchor(anchors);
    let (full_width, full_height) = physical_size(anchors.dpi);
    let width = full_width.min(work.width().max(1));
    let height = full_height.min(work.height().max(1));
    let gap = GAP * i32::try_from(anchors.dpi.max(96)).unwrap_or(96) / 96;
    let region = anchor.height() > height / 2 || source == AnchorSource::MonitorCenter;
    let (x, mut y, mut flipped) = if region {
        // Inside a large anchor: centred, in its upper third.
        let x = anchor.left + (anchor.width() - width) / 2;
        let room = (anchor.height() - height).max(0);
        let y = if source == AnchorSource::MonitorCenter {
            work.top + (work.height() - height) / 3
        } else {
            anchor.top + room / 3
        };
        (x, y, false)
    } else {
        (anchor.left, anchor.bottom + gap, false)
    };
    if !region && y + height > work.bottom {
        let above = anchor.top - gap - height;
        if above >= work.top {
            y = above;
            flipped = true;
        }
    }
    let x = x.clamp(work.left, (work.right - width).max(work.left));
    y = y.clamp(work.top, (work.bottom - height).max(work.top));
    Placement {
        x,
        y,
        width,
        height,
        source,
        flipped,
    }
}

/// Reads the anchor facts for the Explorer frame `target`.
pub fn anchors_for(target: isize, focused: Option<Rect>) -> Anchors {
    platform::anchors_for(target, focused)
}

/// Process id owning `hwnd` (0 if unknown).
pub fn window_process(hwnd: isize) -> u32 {
    platform::window_process(hwnd)
}

#[cfg(windows)]
mod platform {
    use super::{Anchors, Rect};
    use crate::win_context::win32;
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId, GUITHREADINFO,
    };

    fn rect(value: RECT) -> Rect {
        Rect::new(value.left, value.top, value.right, value.bottom)
    }

    pub fn window_process(hwnd: isize) -> u32 {
        if !win32::is_window(hwnd) {
            return 0;
        }
        win32::process_id(win32::hwnd(hwnd))
    }

    /// Message-free Win32 reads only; safe from any thread.
    pub fn anchors_for(target: isize, focused: Option<Rect>) -> Anchors {
        let window = win32::hwnd(target);
        let mut anchors = Anchors {
            focused,
            dpi: 96,
            ..Anchors::default()
        };
        // SAFETY: plain queries with valid out pointers; invalid handles fail.
        unsafe {
            if win32::is_window(target) {
                let mut bounds = RECT::default();
                if GetWindowRect(window, &mut bounds).is_ok() {
                    anchors.window = Some(rect(bounds));
                }
                let dpi = GetDpiForWindow(window);
                if dpi != 0 {
                    anchors.dpi = dpi;
                }
                let thread = GetWindowThreadProcessId(window, None);
                let mut info = GUITHREADINFO {
                    cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if thread != 0
                    && GetGUIThreadInfo(thread, &mut info).is_ok()
                    && !info.hwndCaret.is_invalid()
                {
                    let mut top_left = POINT {
                        x: info.rcCaret.left,
                        y: info.rcCaret.top,
                    };
                    let mut bottom_right = POINT {
                        x: info.rcCaret.right,
                        y: info.rcCaret.bottom,
                    };
                    if ClientToScreen(info.hwndCaret, &mut top_left).as_bool()
                        && ClientToScreen(info.hwndCaret, &mut bottom_right).as_bool()
                    {
                        anchors.caret = Some(Rect::new(
                            top_left.x,
                            top_left.y,
                            bottom_right.x,
                            bottom_right.y,
                        ));
                    }
                }
            }
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor).is_ok() {
                anchors.cursor = Some((cursor.x, cursor.y));
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                anchors.work_area = rect(info.rcWork);
            }
        }
        anchors
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{Anchors, Rect};

    pub fn window_process(_hwnd: isize) -> u32 {
        0
    }

    pub fn anchors_for(_target: isize, focused: Option<Rect>) -> Anchors {
        Anchors {
            focused,
            dpi: 96,
            work_area: Rect::new(0, 0, 1920, 1040),
            ..Anchors::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    fn anchors() -> Anchors {
        Anchors {
            work_area: WORK,
            dpi: 96,
            ..Anchors::default()
        }
    }

    #[test]
    fn scales_the_popup_with_the_target_dpi() {
        assert_eq!(physical_size(96), (560, 420));
        assert_eq!(physical_size(144), (840, 630));
        assert_eq!(physical_size(120), (700, 525));
        assert_eq!(physical_size(0), (560, 420));
    }

    #[test]
    fn follows_the_anchor_chain_in_order() {
        let mut facts = Anchors {
            focused: Some(Rect::new(300, 200, 500, 222)),
            caret: Some(Rect::new(40, 50, 41, 70)),
            window: Some(Rect::new(100, 100, 1300, 900)),
            cursor: Some((900, 900)),
            ..anchors()
        };
        assert_eq!(choose_anchor(&facts).0, AnchorSource::FocusedElement);
        facts.focused = None;
        assert_eq!(choose_anchor(&facts).0, AnchorSource::Caret);
        facts.caret = Some(Rect::new(0, 0, 0, 0)); // empty caret rectangle
        assert_eq!(choose_anchor(&facts).0, AnchorSource::TargetWindow);
        facts.window = Some(Rect::new(5000, 0, 6000, 800)); // other monitor
        assert_eq!(choose_anchor(&facts).0, AnchorSource::Cursor);
        facts.cursor = None;
        let (source, center) = choose_anchor(&facts);
        assert_eq!(source, AnchorSource::MonitorCenter);
        assert_eq!((center.left, center.top), (960, 520));
    }

    #[test]
    fn opens_below_a_small_anchor_and_flips_above_near_the_bottom() {
        let below = place(&Anchors {
            focused: Some(Rect::new(300, 200, 500, 222)),
            ..anchors()
        });
        assert_eq!((below.x, below.y, below.flipped), (300, 228, false));
        let flipped = place(&Anchors {
            focused: Some(Rect::new(300, 900, 500, 922)),
            ..anchors()
        });
        assert!(flipped.flipped);
        assert_eq!(flipped.y, 900 - 6 - 420);
        // Too close to the right edge: shifted back into the work area.
        let right = place(&Anchors {
            caret: Some(Rect::new(1800, 100, 1801, 120)),
            ..anchors()
        });
        assert_eq!(right.x, 1920 - 560);
    }

    #[test]
    fn centres_in_the_upper_third_of_a_large_anchor() {
        let placed = place(&Anchors {
            window: Some(Rect::new(100, 100, 1300, 1000)),
            ..anchors()
        });
        assert_eq!(placed.source, AnchorSource::TargetWindow);
        assert_eq!(placed.x, 100 + (1200 - 560) / 2);
        assert_eq!(placed.y, 100 + (900 - 420) / 3);
        let centre = place(&anchors());
        assert_eq!(centre.source, AnchorSource::MonitorCenter);
        assert_eq!((centre.x, centre.y), ((1920 - 560) / 2, (1040 - 420) / 3));
    }

    #[test]
    fn stays_inside_offset_and_tiny_work_areas_at_high_dpi() {
        // Secondary monitor left of the primary, 150 % scaling.
        let work = Rect::new(-1920, 0, 0, 1040);
        let placed = place(&Anchors {
            focused: Some(Rect::new(-100, 1000, -50, 1030)),
            work_area: work,
            dpi: 144,
            ..Anchors::default()
        });
        assert_eq!((placed.width, placed.height), (840, 630));
        assert!(placed.x >= work.left && placed.x + placed.width <= work.right);
        assert!(placed.y >= work.top && placed.y + placed.height <= work.bottom);
        assert!(placed.flipped);
        // A work area smaller than the popup shrinks it instead of overflowing.
        let tiny = place(&Anchors {
            work_area: Rect::new(0, 0, 400, 300),
            ..anchors()
        });
        assert_eq!((tiny.x, tiny.y, tiny.width, tiny.height), (0, 0, 400, 300));
    }
}
