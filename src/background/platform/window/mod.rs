#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows as imp;

use std::{
    fmt::{Debug, Display},
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::{
        LazyLock,
        atomic::{AtomicIsize, Ordering},
    },
};

use seelen_core::{
    rect::Rect,
    system_state::{FocusedApp, MonitorId, UserAppWindow, WindowHandle, WindowIdentity, ZOrder},
};

use crate::{
    error::Result,
    utils::lock_free::{SyncHashMap, TracedMutex},
};

use super::{monitor::Monitor, process::Process};

/// Shared with the service (`SvcAction`), so it lives in core.
pub use seelen_core::system_state::WindowState;

#[cfg(windows)]
pub use self::windows::WindowsWindowExt;

static DRAGGING_WINDOW: AtomicIsize = AtomicIsize::new(0);
static LAST_DRAGGED_WINDOW: AtomicIsize = AtomicIsize::new(0);
static RECT_BEFORE_DRAG: LazyLock<TracedMutex<Option<Rect>>> =
    LazyLock::new(|| TracedMutex::new(None));
static LAST_CONSTRAINED_ATTEMPT: LazyLock<SyncHashMap<WindowHandle, ConstrainAttempt>> =
    LazyLock::new(SyncHashMap::new);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkAreaConstrainMode {
    /// Full work-area fit on startup, window creation/show/state-change, revalidation, and AppBar/monitor changes.
    FitWorkArea { expand_maximized: bool },
    /// Triggered on programmatic `RectChanged` (when `!is_dragging()`).
    OnProgrammaticRectChange,
    /// Triggered on `MoveSizeEnded` after user mouse drag/resize: rescues top/left titlebars without overriding user-chosen window sizes.
    KeepTitlebarAccessible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowWorkAreaKind {
    Maximized { frameless: bool },
    Unmaximized { resizable: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConstrainAttempt {
    work_area: Rect,
    requested_outer: Rect,
}

/// A native top-level or child window of any application.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Window(imp::NativeWindow);

impl Window {
    pub fn get_foregrounded() -> Self {
        Self(imp::NativeWindow::get_foregrounded())
    }

    /// All the top-level windows, in z-order (topmost first).
    pub fn enumerate() -> Result<Vec<Self>> {
        Ok(imp::NativeWindow::enumerate()?
            .into_iter()
            .map(Self)
            .collect())
    }

    /// Native handle, enough to identify the window at runtime. Never persist it nor keep it for
    /// async/security sensitive work, use [`Window::id`] for those (see [`WindowHandle`]).
    #[inline]
    pub fn handle(&self) -> WindowHandle {
        self.0.handle()
    }

    /// Identity that stays unique across Seelen restarts and reboots, unlike [`Window::handle`]
    /// whose value can be reused by the OS once the window is destroyed. Use it for persisted,
    /// async or security sensitive data; at runtime prefer the cheaper [`Window::handle`].
    ///
    /// Only meaningful for live windows: a destroyed window has no process to identify it with, so
    /// only its handle is returned.
    pub fn id(&self) -> WindowIdentity {
        let hwnd = self.handle();
        let pid = self.process_id();
        if pid == 0 {
            return WindowIdentity::from_handle(hwnd);
        }
        WindowIdentity {
            handle: hwnd,
            pid,
            process_created_at: self.process().created_at().unwrap_or(0),
        }
    }

    pub fn is_electron(&self) -> bool {
        self.0.is_electron()
    }

    pub fn title(&self) -> String {
        self.0.title()
    }

    pub fn class(&self) -> String {
        self.0.class()
    }

    pub fn process_id(&self) -> u32 {
        self.0.process_id()
    }

    pub fn process(&self) -> Process {
        Process::from_id(self.process_id())
    }

    pub fn exe_path(&self) -> Result<PathBuf> {
        self.process().exe_path()
    }

    pub fn app_display_name(&self) -> Result<String> {
        self.0.app_display_name()
    }

    pub fn outer_rect(&self) -> Result<Rect> {
        self.0.outer_rect()
    }

    pub fn inner_rect(&self) -> Result<Rect> {
        self.0.inner_rect()
    }

    pub fn parent(&self) -> Option<Self> {
        self.0.parent().map(Self)
    }

    pub fn owner(&self) -> Option<Self> {
        self.0.owner().map(Self)
    }

    pub fn children(&self) -> Result<Vec<Self>> {
        Ok(self.0.children()?.into_iter().map(Self).collect())
    }

    pub fn monitor(&self) -> Monitor {
        self.0.monitor()
    }

    pub fn monitor_id(&self) -> MonitorId {
        self.monitor()
            .stable_id()
            .unwrap_or_else(|_| MonitorId("null".to_string()))
    }

    pub fn snapshot(&self) -> UserAppWindow {
        self.0.snapshot()
    }

    pub fn focused_app_snapshot(&self) -> FocusedApp {
        self.0.focused_app_snapshot()
    }

    /// false if the window was already destroyed.
    pub fn is_window(&self) -> bool {
        self.0.is_window()
    }

    pub fn is_visible(&self) -> bool {
        self.0.is_visible()
    }

    pub fn is_minimized(&self) -> bool {
        self.0.is_minimized()
    }

    pub fn is_maximized(&self) -> bool {
        self.0.is_maximized()
    }

    /// Hidden by the compositor while still being visible for the window system
    /// (e.g. windows of other virtual desktops or suspended apps).
    pub fn is_cloaked(&self) -> bool {
        self.0.is_cloaked()
    }

    pub fn is_focused(&self) -> bool {
        self.0.is_focused()
    }

    /// Ignores the desktop and Seelen UI widgets.
    pub fn is_fullscreen(&self) -> bool {
        self.0.is_fullscreen()
    }

    /// Windows that are part of the desktop shell (the wallpaper and desktop icons surface).
    pub fn is_desktop(&self) -> bool {
        self.0.is_desktop()
    }

    /// read inner called doc for more info
    pub fn is_interactable_and_not_hidden(&self) -> bool {
        imp::is_interactable_window(self)
    }

    pub fn set_state(&self, state: WindowState) -> Result<()> {
        self.0.set_state(state)
    }

    /// Like [`Window::set_state`] but without waiting for the window to process it.
    pub fn set_state_async(&self, state: WindowState) -> Result<()> {
        self.0.set_state_async(state)
    }

    /// Moves and resizes the window without changing its z-order nor activating it.
    pub fn set_rect(&self, rect: &Rect) -> Result<()> {
        self.0.set_rect(rect)
    }

    /// Like [`Window::set_rect`] without blocking on the target window's message thread.
    pub fn set_rect_async(&self, rect: &Rect) -> Result<()> {
        self.0.set_rect_async(rect)
    }

    pub fn clear_constrain_attempt(handle: WindowHandle) {
        LAST_CONSTRAINED_ATTEMPT.remove(&handle);
    }

    /// Constrains a maximized or unmaximized app window within its monitor's `work_area`
    /// so top menu bars and bottom/side Docks never trap titlebars or occlude oversized windows.
    pub fn constrain_to_work_area(&self, mode: WorkAreaConstrainMode) -> bool {
        if self.is_dragging() {
            return false;
        }
        let Some(kind) = self.0.work_area_constrain_kind() else {
            return false;
        };
        if !self.is_interactable_and_not_hidden() {
            return false;
        }

        let (Ok(outer), Ok(inner)) = (self.outer_rect(), self.inner_rect()) else {
            return false;
        };
        let monitor = self.monitor();
        let (Ok(monitor_rect), Ok(work_area)) = (monitor.rect(), monitor.work_area()) else {
            return false;
        };

        let Some(target_outer) = compute_work_area_constrained_outer_rect(
            &outer,
            &inner,
            &monitor_rect,
            &work_area,
            kind,
            mode,
        ) else {
            return false;
        };

        let top_safe = work_area.top <= monitor_rect.top || inner.top >= work_area.top - 1;
        let left_safe = work_area.left <= monitor_rect.left || inner.left >= work_area.left - 1;
        let attempt = ConstrainAttempt {
            work_area: work_area.clone(),
            requested_outer: target_outer.clone(),
        };
        let already_attempted = LAST_CONSTRAINED_ATTEMPT
            .get(&self.handle(), |prev| *prev == attempt)
            .unwrap_or(false);
        if already_attempted && top_safe && left_safe {
            return false;
        }
        if LAST_CONSTRAINED_ATTEMPT.len() > 256 {
            LAST_CONSTRAINED_ATTEMPT.clear();
        }
        LAST_CONSTRAINED_ATTEMPT.upsert(self.handle(), attempt);

        self.set_rect_async(&target_outer).is_ok()
    }

    /// Re-constrains all eligible app windows across monitors.
    pub fn constrain_all_windows_to_work_area(mode: WorkAreaConstrainMode) {
        for window in Self::enumerate().unwrap_or_default() {
            window.constrain_to_work_area(mode);
        }
    }

    /// Changes the z-order of the window without moving nor activating it.
    pub fn set_z_order(&self, order: ZOrder) -> Result<()> {
        self.0.set_z_order(order)
    }

    /// Places the window just below `other` in the z-order, without activating it.
    pub fn place_below(&self, other: &Window) -> Result<()> {
        self.0.place_below(&other.0)
    }

    /// Asks the window to close, as if the user clicked its close button.
    pub fn close(&self) -> Result<()> {
        self.0.close()
    }

    /// The user can resize the window by dragging its borders.
    pub fn is_resizable(&self) -> bool {
        self.0.is_resizable()
    }

    /// The window stays above every window that is not always on top.
    pub fn is_always_on_top(&self) -> bool {
        self.0.is_always_on_top()
    }

    pub fn unminimize(&self) -> Result<()> {
        if self.is_minimized() {
            self.set_state(WindowState::Restored)?;
        }
        Ok(())
    }

    pub fn focus(&self) -> Result<()> {
        if self.is_minimized() {
            return Ok(());
        }
        self.0.focus()
    }

    pub fn is_dragging(&self) -> bool {
        DRAGGING_WINDOW.load(Ordering::SeqCst) == self.handle()
    }

    pub fn is_last_dragged(&self) -> bool {
        LAST_DRAGGED_WINDOW.load(Ordering::SeqCst) == self.handle()
    }

    pub fn set_dragging(&self, dragging: bool) {
        if dragging {
            Self::clear_constrain_attempt(self.handle());
            DRAGGING_WINDOW.store(self.handle(), Ordering::SeqCst);
            LAST_DRAGGED_WINDOW.store(self.handle(), Ordering::SeqCst);
            *RECT_BEFORE_DRAG.lock() = self.inner_rect().ok();
        } else {
            DRAGGING_WINDOW.store(0, Ordering::SeqCst);
            // the rect is not cleaned up, so it can still be used on drag end
        }
    }

    /// if dragging returns the rect of the window before dragging
    /// otherwise returns the current rect
    pub fn get_rect_before_dragging(&self) -> Result<Rect> {
        if self.is_dragging() || self.is_last_dragged() {
            let guard = RECT_BEFORE_DRAG.lock();
            if let Some(rect) = guard.as_ref() {
                return Ok(rect.clone());
            }
        }
        self.inner_rect()
    }
}

/// Restores a window from a value previously returned by [`Window::handle`].
impl From<WindowHandle> for Window {
    fn from(handle: WindowHandle) -> Self {
        Self(imp::NativeWindow::from(handle))
    }
}

/// Resolves an identity (e.g. received from a widget or loaded from disk), failing if the window
/// was destroyed or its handle now belongs to another window. Handle-only identities (sent or
/// stored by older versions) can't be validated and are trusted.
///
/// There is no infallible conversion on purpose: for a trusted identity of a live window (e.g. one
/// tracked by Seelen) use its handle instead, `Window::from(identity.hwnd)`.
impl TryFrom<&WindowIdentity> for Window {
    type Error = crate::error::AppError;

    fn try_from(identity: &WindowIdentity) -> Result<Self> {
        let window = Self::from(identity.handle);
        if !window.is_window() {
            return Err("the window no longer exists".into());
        }
        if !identity.is_handle_only() && window.id() != *identity {
            return Err("the window handle now belongs to another window".into());
        }
        Ok(window)
    }
}

/// Computes the adjusted outer [`Rect`] so a window's visible DWM `inner` rect respects
/// `work_area` (`MONITORINFO.rcWork`) and never traps titlebars under top/left AppBars.
pub(crate) fn compute_work_area_constrained_outer_rect(
    outer: &Rect,
    inner: &Rect,
    monitor_rect: &Rect,
    work_area: &Rect,
    kind: WindowWorkAreaKind,
    mode: WorkAreaConstrainMode,
) -> Option<Rect> {
    let work_w = work_area.right - work_area.left;
    let work_h = work_area.bottom - work_area.top;
    let inner_w = inner.right - inner.left;
    let inner_h = inner.bottom - inner.top;
    if work_w <= 0 || work_h <= 0 || inner_w <= 0 || inner_h <= 0 {
        return None;
    }

    let shadow_left = outer.left - inner.left;
    let shadow_top = outer.top - inner.top;
    let shadow_right = outer.right - inner.right;
    let shadow_bottom = outer.bottom - inner.bottom;
    const MAX_FRAME_DELTA: i32 = 64;
    if shadow_left.abs() > MAX_FRAME_DELTA
        || shadow_top.abs() > MAX_FRAME_DELTA
        || shadow_right.abs() > MAX_FRAME_DELTA
        || shadow_bottom.abs() > MAX_FRAME_DELTA
    {
        return None;
    }

    let monitor_w = monitor_rect.right - monitor_rect.left;
    let monitor_h = monitor_rect.bottom - monitor_rect.top;

    let target_inner = match kind {
        WindowWorkAreaKind::Maximized { frameless } => {
            if mode == WorkAreaConstrainMode::KeepTitlebarAccessible {
                return None;
            }
            let expand_maximized = matches!(
                mode,
                WorkAreaConstrainMode::FitWorkArea {
                    expand_maximized: true
                }
            ) && frameless;
            let spills_outside = inner.left < work_area.left - 1
                || inner.top < work_area.top - 1
                || inner.right > work_area.right + 1
                || inner.bottom > work_area.bottom + 1;
            let spans_work_or_monitor_axis = inner_w >= work_w - 2
                || inner_h >= work_h - 2
                || (monitor_w > 0 && inner_w >= monitor_w - 2)
                || (monitor_h > 0 && inner_h >= monitor_h - 2);

            if expand_maximized && spans_work_or_monitor_axis {
                work_area.clone()
            } else if spills_outside {
                Rect {
                    left: inner.left.max(work_area.left),
                    top: inner.top.max(work_area.top),
                    right: inner.right.min(work_area.right),
                    bottom: inner.bottom.min(work_area.bottom),
                }
            } else {
                return None;
            }
        }
        WindowWorkAreaKind::Unmaximized { resizable } => {
            let intrudes_top_bar =
                work_area.top > monitor_rect.top && inner.top < work_area.top - 1;
            let intrudes_left_bar =
                work_area.left > monitor_rect.left && inner.left < work_area.left - 1;
            let exceeds_work_w = resizable && inner_w > work_w + 1;
            let exceeds_work_h = resizable && inner_h > work_h + 1;
            let spans_full_monitor = (monitor_w > 0 && inner_w >= monitor_w - 2)
                || (monitor_h > 0 && inner_h >= monitor_h - 2);
            let allow_shrink_oversized = match mode {
                WorkAreaConstrainMode::FitWorkArea { .. } => true,
                WorkAreaConstrainMode::OnProgrammaticRectChange => {
                    intrudes_top_bar || intrudes_left_bar || spans_full_monitor
                }
                WorkAreaConstrainMode::KeepTitlebarAccessible => false,
            };
            let shrink_w = allow_shrink_oversized && exceeds_work_w;
            let shrink_h = allow_shrink_oversized && exceeds_work_h;

            if !intrudes_top_bar && !intrudes_left_bar && !shrink_w && !shrink_h {
                return None;
            }

            let target_w = if shrink_w { work_w } else { inner_w };
            let target_h = if shrink_h { work_h } else { inner_h };
            let mut target_left = inner.left;
            let mut target_top = inner.top;

            if intrudes_top_bar || shrink_h {
                target_top = work_area.top;
            }
            if intrudes_left_bar || shrink_w {
                target_left = work_area.left;
            } else if shrink_h {
                let max_left = (work_area.right - target_w).max(work_area.left);
                target_left = target_left.clamp(work_area.left, max_left);
            }

            Rect {
                left: target_left,
                top: target_top,
                right: target_left + target_w,
                bottom: target_top + target_h,
            }
        }
    };

    if target_inner.right <= target_inner.left || target_inner.bottom <= target_inner.top {
        return None;
    }

    let target_outer = Rect {
        left: target_inner.left + shadow_left,
        top: target_inner.top + shadow_top,
        right: target_inner.right + shadow_right,
        bottom: target_inner.bottom + shadow_bottom,
    };

    let changed = (outer.left - target_outer.left).abs() > 1
        || (outer.top - target_outer.top).abs() > 1
        || (outer.right - target_outer.right).abs() > 1
        || (outer.bottom - target_outer.bottom).abs() > 1;
    changed.then_some(target_outer)
}

impl Hash for Window {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.handle().hash(state);
    }
}

impl Debug for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Debug::fmt(&self.0, f)
    }
}

impl Display for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_frameless_maximized_window_with_dwm_resize_border_to_work_area() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let work_area = Rect {
            left: 0,
            top: 49,
            right: 3840,
            bottom: 2016,
        };
        let outer = Rect {
            left: -11,
            top: -11,
            right: 3851,
            bottom: 2171,
        };
        let inner = Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };

        let target = compute_work_area_constrained_outer_rect(
            &outer,
            &inner,
            &monitor,
            &work_area,
            WindowWorkAreaKind::Maximized { frameless: true },
            WorkAreaConstrainMode::FitWorkArea {
                expand_maximized: false,
            },
        );
        assert_eq!(
            target,
            Some(Rect {
                left: -11,
                top: 38,
                right: 3851,
                bottom: 2027,
            })
        );

        // Idempotent once clamped to the work area.
        assert_eq!(
            compute_work_area_constrained_outer_rect(
                &target.unwrap(),
                &work_area,
                &monitor,
                &work_area,
                WindowWorkAreaKind::Maximized { frameless: true },
                WorkAreaConstrainMode::FitWorkArea {
                    expand_maximized: true,
                },
            ),
            None
        );
    }

    #[test]
    fn expands_clamped_frameless_window_when_work_area_grows_on_app_bar_change() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let grown_work_area = Rect {
            left: 0,
            top: 49,
            right: 3840,
            bottom: 2160,
        };
        let clamped_outer = Rect {
            left: -11,
            top: 38,
            right: 3851,
            bottom: 2027,
        };
        let clamped_inner = Rect {
            left: 0,
            top: 49,
            right: 3840,
            bottom: 2016,
        };

        assert_eq!(
            compute_work_area_constrained_outer_rect(
                &clamped_outer,
                &clamped_inner,
                &monitor,
                &grown_work_area,
                WindowWorkAreaKind::Maximized { frameless: true },
                WorkAreaConstrainMode::FitWorkArea {
                    expand_maximized: false,
                },
            ),
            None
        );

        assert_eq!(
            compute_work_area_constrained_outer_rect(
                &clamped_outer,
                &clamped_inner,
                &monitor,
                &grown_work_area,
                WindowWorkAreaKind::Maximized { frameless: true },
                WorkAreaConstrainMode::FitWorkArea {
                    expand_maximized: true,
                },
            ),
            Some(Rect {
                left: -11,
                top: 38,
                right: 3851,
                bottom: 2171,
            })
        );
    }

    #[test]
    fn preserves_size_capped_window_without_stretching_beyond_its_bounds() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let work_area = Rect {
            left: 0,
            top: 49,
            right: 3840,
            bottom: 2016,
        };
        let capped_rect = Rect {
            left: 0,
            top: 0,
            right: 600,
            bottom: 800,
        };

        assert_eq!(
            compute_work_area_constrained_outer_rect(
                &capped_rect,
                &capped_rect,
                &monitor,
                &work_area,
                WindowWorkAreaKind::Maximized { frameless: true },
                WorkAreaConstrainMode::FitWorkArea {
                    expand_maximized: true,
                },
            ),
            Some(Rect {
                left: 0,
                top: 49,
                right: 600,
                bottom: 800,
            })
        );
    }

    #[test]
    fn constrains_oversized_unmaximized_tauri_window_trapped_under_top_bar_and_dock() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 2880,
            bottom: 1800,
        };
        let work_area = Rect {
            left: 0,
            top: 56,
            right: 2880,
            bottom: 1636,
        };
        let outer = Rect {
            left: 0,
            top: 0,
            right: 2906,
            bottom: 1815,
        };
        let inner = Rect {
            left: 11,
            top: 0,
            right: 2895,
            bottom: 1804,
        };
        let expected = Rect {
            left: -11,
            top: 56,
            right: 2891,
            bottom: 1647,
        };

        for mode in [
            WorkAreaConstrainMode::FitWorkArea {
                expand_maximized: false,
            },
            WorkAreaConstrainMode::OnProgrammaticRectChange,
        ] {
            assert_eq!(
                compute_work_area_constrained_outer_rect(
                    &outer,
                    &inner,
                    &monitor,
                    &work_area,
                    WindowWorkAreaKind::Unmaximized { resizable: true },
                    mode,
                ),
                Some(expected.clone())
            );
            assert_eq!(
                compute_work_area_constrained_outer_rect(
                    &expected,
                    &work_area,
                    &monitor,
                    &work_area,
                    WindowWorkAreaKind::Unmaximized { resizable: true },
                    mode,
                ),
                None
            );
        }
    }

    #[test]
    fn shifts_normal_floating_window_down_from_top_bar_preserving_size() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 2880,
            bottom: 1800,
        };
        let work_area = Rect {
            left: 0,
            top: 56,
            right: 2880,
            bottom: 1636,
        };
        let outer = Rect {
            left: 192,
            top: 10,
            right: 1208,
            bottom: 718,
        };
        let inner = Rect {
            left: 200,
            top: 10,
            right: 1200,
            bottom: 710,
        };
        let expected = Rect {
            left: 192,
            top: 56,
            right: 1208,
            bottom: 764,
        };

        for mode in [
            WorkAreaConstrainMode::FitWorkArea {
                expand_maximized: false,
            },
            WorkAreaConstrainMode::OnProgrammaticRectChange,
            WorkAreaConstrainMode::KeepTitlebarAccessible,
        ] {
            assert_eq!(
                compute_work_area_constrained_outer_rect(
                    &outer,
                    &inner,
                    &monitor,
                    &work_area,
                    WindowWorkAreaKind::Unmaximized { resizable: true },
                    mode,
                ),
                Some(expected.clone())
            );
        }
    }

    #[test]
    fn leaves_normal_floating_window_inside_work_area_untouched() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 2880,
            bottom: 1800,
        };
        let work_area = Rect {
            left: 0,
            top: 56,
            right: 2880,
            bottom: 1636,
        };
        let inside_rect = Rect {
            left: 300,
            top: 120,
            right: 1500,
            bottom: 920,
        };
        assert_eq!(
            compute_work_area_constrained_outer_rect(
                &inside_rect,
                &inside_rect,
                &monitor,
                &work_area,
                WindowWorkAreaKind::Unmaximized { resizable: true },
                WorkAreaConstrainMode::FitWorkArea {
                    expand_maximized: false,
                },
            ),
            None
        );

        let user_stretched = Rect {
            left: 200,
            top: 80,
            right: 1400,
            bottom: 1750,
        };
        assert_eq!(
            compute_work_area_constrained_outer_rect(
                &user_stretched,
                &user_stretched,
                &monitor,
                &work_area,
                WindowWorkAreaKind::Unmaximized { resizable: true },
                WorkAreaConstrainMode::KeepTitlebarAccessible,
            ),
            None
        );
    }
}
