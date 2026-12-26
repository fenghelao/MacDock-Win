//! IME and focus gate of the M4.3 type-to-filter trigger.
//!
//! The keyboard hook callback may not call COM, UIA or send messages to other
//! processes (a slow callback is silently unhooked by Windows, pitfall #1), so
//! the gate is split in two:
//!
//! * a guard thread (this module) works out, off the hook, whether the window
//!   in front may be typed into: it is an Explorer window or a supported file
//!   dialog, no IME is open in native (e.g. Chinese) mode, no IME candidate
//!   window is shown, the focused control is not an Edit/Document (UIA control
//!   type, with the window class as fallback), there is no caret and no menu
//!   is open. The verdict is published as a small [`GateSnapshot`];
//! * the hook callback only reads the snapshot (never blocking) and re-checks
//!   the cheap parts itself (foreground window, focused window, caret, menu —
//!   `GetGUIThreadInfo`, no message is sent).
//!
//! The snapshot is refreshed on WinEvents (foreground, focus, IME show/hide),
//! when the hook sees a modifier or IME key released (the usual 中/英 toggles)
//! and on a short timer; it is only trusted while its epoch is current and it
//! is younger than [`GATE_TTL_MS`]. Anything unknown blocks the trigger, and a
//! blocked trigger simply lets the key through (design §4, IME ②③).

use serde::Serialize;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A snapshot older than this is not trusted by the hook.
pub const GATE_TTL_MS: u64 = 1_000;
/// Periodic refresh while the trigger is installed (IME mode changes made with
/// the mouse raise no event).
pub const REFRESH_INTERVAL_MS: u32 = 250;
/// How long "is this window a target" and the focus control kind are reused.
pub const CLASSIFY_TTL_MS: u64 = 2_000;
/// Bound of each `WM_IME_CONTROL` query sent to the target's IME window.
pub const IME_QUERY_TIMEOUT_MS: u32 = 50;

/// UIA control type ids that take text (`UIA_EditControlTypeId`,
/// `UIA_DocumentControlTypeId`).
const UIA_EDIT: i32 = 50004;
const UIA_DOCUMENT: i32 = 50030;
/// `IME_CMODE_NATIVE`: the IME converts to the native script (中文 / かな / 한글).
const IME_CMODE_NATIVE: usize = 0x1;

/// "May the window in front be typed into?" — decided by the integration
/// (Explorer / supported file dialog, popup switched on, not elevated).
pub type TargetTest = Arc<dyn Fn(isize) -> bool + Send + Sync>;

/// IME state of the focused window, from `WM_IME_CONTROL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeState {
    /// The window has no IME window at all.
    NoIme,
    Closed,
    /// `native`: conversion mode converts to the native script; `None` when
    /// the mode could not be read.
    Open {
        native: Option<bool>,
    },
    /// The IME window did not answer in time.
    Unknown,
}

/// Maps raw `IMC_GETOPENSTATUS` / `IMC_GETCONVERSIONMODE` answers.
pub fn ime_state(has_ime_window: bool, open: Option<usize>, conversion: Option<usize>) -> ImeState {
    if !has_ime_window {
        return ImeState::NoIme;
    }
    match open {
        None => ImeState::Unknown,
        Some(0) => ImeState::Closed,
        Some(_) => ImeState::Open {
            native: conversion.map(|mode| mode & IME_CMODE_NATIVE != 0),
        },
    }
}

/// What kind of control has the keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusKind {
    /// Edit / Document: the user is typing text (address bar, search box,
    /// rename box, file-name box).
    TextInput,
    /// A list, tree or other non-text control.
    Other,
    /// Neither UIA nor the window class told.
    Unknown,
}

/// Focus kind from the UIA control type of the focused element, falling back
/// to the focused window's class.
pub fn classify_focus(control_type: Option<i32>, class_name: &str) -> FocusKind {
    match control_type {
        Some(UIA_EDIT | UIA_DOCUMENT) => return FocusKind::TextInput,
        Some(_) => return FocusKind::Other,
        None => {}
    }
    let class = class_name.to_ascii_lowercase();
    if class == "edit" || class.starts_with("richedit") || class.contains("edit") {
        FocusKind::TextInput
    } else if matches!(
        class.as_str(),
        "directuihwnd" | "syslistview32" | "systreeview32" | "shelldll_defview"
    ) {
        FocusKind::Other
    } else {
        FocusKind::Unknown
    }
}

/// Everything the gate looks at for the window in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateFacts {
    /// Explorer or a supported file dialog whose popup is switched on.
    pub target: bool,
    pub ime: ImeState,
    pub candidate_visible: bool,
    pub focus: FocusKind,
    pub caret: bool,
    pub menu: bool,
}

/// Why typing does not open the popup (the key goes through untouched).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    NotTarget,
    /// An IME is open in native mode: the key belongs to its composition.
    ImeOpen,
    ImeUnknown,
    CandidateWindow,
    TextFocus,
    UnknownFocus,
    Caret,
    Menu,
}

/// The gate verdict. Conservative: anything unknown blocks.
pub fn verdict(facts: &GateFacts) -> Result<(), Blocked> {
    if !facts.target {
        return Err(Blocked::NotTarget);
    }
    if facts.candidate_visible {
        return Err(Blocked::CandidateWindow);
    }
    match facts.ime {
        ImeState::NoIme
        | ImeState::Closed
        | ImeState::Open {
            native: Some(false),
        } => {}
        ImeState::Open { .. } => return Err(Blocked::ImeOpen),
        ImeState::Unknown => return Err(Blocked::ImeUnknown),
    }
    if facts.menu {
        return Err(Blocked::Menu);
    }
    if facts.caret {
        return Err(Blocked::Caret);
    }
    match facts.focus {
        FocusKind::TextInput => Err(Blocked::TextFocus),
        FocusKind::Unknown => Err(Blocked::UnknownFocus),
        FocusKind::Other => Ok(()),
    }
}

/// Cheap focus facts of a window's GUI thread (`GetGUIThreadInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FocusState {
    pub focus: isize,
    pub caret: bool,
    /// A menu is open or the window is being moved/sized.
    pub menu: bool,
}

/// The verdict for one foreground window, as read by the hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateSnapshot {
    pub window: isize,
    /// Focused window when the verdict was made.
    pub focus: isize,
    pub allowed: bool,
    pub epoch: u64,
    pub at_ms: u64,
}

impl GateSnapshot {
    /// Trusted only for the current epoch and within [`GATE_TTL_MS`].
    pub fn is_fresh(&self, epoch: u64, now_ms: u64) -> bool {
        self.epoch == epoch && now_ms.saturating_sub(self.at_ms) <= GATE_TTL_MS
    }
}

/// Shared between the guard thread (writer) and the hook (reader).
pub struct GateCache {
    snapshot: Mutex<Option<GateSnapshot>>,
    epoch: AtomicU64,
    /// Guard thread id, for refresh requests (0: none running).
    guard_thread: AtomicU32,
}

impl Default for GateCache {
    fn default() -> Self {
        Self::new()
    }
}

impl GateCache {
    pub const fn new() -> Self {
        Self {
            snapshot: Mutex::new(None),
            epoch: AtomicU64::new(0),
            guard_thread: AtomicU32::new(0),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Makes every published snapshot stale (something may have changed).
    pub fn invalidate(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Guard side: may wait briefly for the lock.
    pub fn publish(&self, snapshot: GateSnapshot) {
        match self.snapshot.lock() {
            Ok(mut current) => *current = Some(snapshot),
            Err(poisoned) => *poisoned.into_inner() = Some(snapshot),
        }
    }

    pub fn clear(&self) {
        self.invalidate();
        match self.snapshot.lock() {
            Ok(mut current) => *current = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }

    /// Hook side: never blocks — a busy lock reads as "no verdict", which
    /// lets the key through.
    pub fn read(&self) -> Option<GateSnapshot> {
        self.snapshot.try_lock().ok().and_then(|snapshot| *snapshot)
    }

    pub fn guard_thread(&self) -> u32 {
        self.guard_thread.load(Ordering::SeqCst)
    }

    fn set_guard_thread(&self, thread_id: u32) {
        self.guard_thread.store(thread_id, Ordering::SeqCst);
    }
}

/// The process-wide gate read by the keyboard hook.
pub static GATE: GateCache = GateCache::new();

/// Monotonic milliseconds shared by the guard and the hook.
pub fn now_ms() -> u64 {
    platform::now_ms()
}

/// IME UI windows currently shown (from `EVENT_OBJECT_IME_SHOW` / `_HIDE`).
#[derive(Debug, Default)]
pub struct ImeWindows(Vec<isize>);

impl ImeWindows {
    pub fn shown(&mut self, window: isize) {
        if window != 0 && !self.0.contains(&window) && self.0.len() < 16 {
            self.0.push(window);
        }
    }

    pub fn hidden(&mut self, window: isize) {
        self.0.retain(|shown| *shown != window);
    }

    /// Drops windows that are gone or no longer visible; `true` if any is left.
    pub fn any_visible(&mut self, is_visible: impl Fn(isize) -> bool) -> bool {
        self.0.retain(|window| is_visible(*window));
        !self.0.is_empty()
    }
}

/// Reuses a value for [`CLASSIFY_TTL_MS`] while its key is unchanged.
#[derive(Debug)]
pub struct Recent<K, V> {
    entry: Option<(K, V, u64)>,
}

impl<K, V> Default for Recent<K, V> {
    fn default() -> Self {
        Self { entry: None }
    }
}

impl<K: PartialEq + Copy, V: Copy> Recent<K, V> {
    pub fn get_or(&mut self, key: K, now_ms: u64, compute: impl FnOnce() -> V) -> V {
        if let Some((cached, value, at)) = self.entry {
            if cached == key && now_ms.saturating_sub(at) <= CLASSIFY_TTL_MS {
                return value;
            }
        }
        let value = compute();
        self.entry = Some((key, value, now_ms));
        value
    }

    pub fn forget(&mut self) {
        self.entry = None;
    }
}

/// Reads the cheap focus facts of `window`'s GUI thread.
pub fn focus_state(window: isize) -> Option<FocusState> {
    platform::focus_state(window)
}

/// IME state of `window` (bounded cross-process query; guard thread only).
pub fn ime_state_of(window: isize) -> ImeState {
    platform::ime_state_of(window)
}

/// The running guard thread.
pub struct GuardThread(platform::GuardThread);

impl GuardThread {
    /// Starts the guard for `target`, publishing into [`GATE`].
    pub fn spawn(target: TargetTest) -> crate::error::AppResult<Self> {
        platform::GuardThread::spawn(target).map(Self)
    }

    /// Stops the guard; the published verdict is dropped.
    pub fn stop(self) {
        self.0.stop();
        GATE.set_guard_thread(0);
        GATE.clear();
    }
}

/// Asks the guard thread for a new verdict (hook side: posts, never waits).
pub fn request_refresh() {
    platform::request_refresh(GATE.guard_thread());
}

#[cfg(windows)]
mod platform {
    use super::{
        classify_focus, ime_state, verdict, FocusKind, FocusState, GateFacts, GateSnapshot,
        ImeState, ImeWindows, Recent, TargetTest, GATE, IME_QUERY_TIMEOUT_MS, REFRESH_INTERVAL_MS,
    };
    use crate::error::{AppError, AppResult};
    use crate::uia_dialog::FocusProbe;
    use crate::win_context::win32;
    use std::cell::RefCell;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetForegroundWindow, GetGUIThreadInfo, GetMessageW,
        GetWindowThreadProcessId, KillTimer, PeekMessageW, PostThreadMessageW, SendMessageTimeoutW,
        SetTimer, TranslateMessage, EVENT_OBJECT_FOCUS, EVENT_OBJECT_IME_CHANGE,
        EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, EVENT_SYSTEM_FOREGROUND, GUITHREADINFO,
        GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, MSG, PM_NOREMOVE,
        PM_REMOVE, SMTO_ABORTIFHUNG, SMTO_BLOCK, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
        WM_APP, WM_QUIT, WM_TIMER, WM_USER,
    };

    /// Refresh request posted by the hook or by our own WinEvent callback.
    const WM_GUARD_REFRESH: u32 = WM_APP + 0x31;
    /// `WM_IME_CONTROL` and its sub-commands (imm.h).
    const WM_IME_CONTROL: u32 = 0x0283;
    const IMC_GETCONVERSIONMODE: usize = 0x0001;
    const IMC_GETOPENSTATUS: usize = 0x0005;

    pub fn now_ms() -> u64 {
        // SAFETY: no preconditions.
        unsafe { GetTickCount64() }
    }

    pub fn focus_state(window: isize) -> Option<FocusState> {
        if window == 0 {
            return None;
        }
        // SAFETY: tolerates stale handles (returns 0).
        let thread = unsafe { GetWindowThreadProcessId(win32::hwnd(window), None) };
        if thread == 0 {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a properly sized out structure; no message is sent.
        unsafe { GetGUIThreadInfo(thread, &mut info).ok()? };
        let busy = GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE | GUI_INMOVESIZE;
        Some(FocusState {
            focus: win32::raw(info.hwndFocus),
            caret: !info.hwndCaret.0.is_null(),
            menu: (info.flags & busy).0 != 0,
        })
    }

    fn ime_control(ime: HWND, command: usize) -> Option<usize> {
        let mut result = 0usize;
        // SAFETY: bounded, hang-aware send without pointers.
        let ok = unsafe {
            SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                WPARAM(command),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                IME_QUERY_TIMEOUT_MS,
                Some(&mut result),
            )
        };
        (ok.0 != 0).then_some(result)
    }

    pub fn ime_state_of(window: isize) -> ImeState {
        if window == 0 {
            return ImeState::Unknown;
        }
        // SAFETY: returns a null handle when the window has no IME window.
        let ime = unsafe { ImmGetDefaultIMEWnd(win32::hwnd(window)) };
        if ime.0.is_null() {
            return ime_state(false, None, None);
        }
        let open = ime_control(ime, IMC_GETOPENSTATUS);
        let conversion = open
            .filter(|open| *open != 0)
            .and_then(|_| ime_control(ime, IMC_GETCONVERSIONMODE));
        ime_state(true, open, conversion)
    }

    pub fn request_refresh(thread_id: u32) {
        if thread_id != 0 {
            // SAFETY: posting to a thread id; failure only loses one refresh.
            let _ =
                unsafe { PostThreadMessageW(thread_id, WM_GUARD_REFRESH, WPARAM(0), LPARAM(0)) };
        }
    }

    struct Guard {
        target: TargetTest,
        probe: FocusProbe,
        ime_windows: ImeWindows,
        is_target: Recent<isize, bool>,
        focus_kind: Recent<isize, FocusKind>,
        last_verdict: Option<(isize, Result<(), super::Blocked>)>,
    }

    thread_local! {
        // WinEvent callbacks and refreshes run on the guard thread only.
        static GUARD: RefCell<Option<Guard>> = const { RefCell::new(None) };
    }

    impl Guard {
        fn refresh(&mut self) {
            let epoch = GATE.epoch();
            let now = now_ms();
            // SAFETY: no preconditions.
            let window = win32::raw(unsafe { GetForegroundWindow() });
            let target = window != 0 && {
                let test = &self.target;
                self.is_target.get_or(window, now, || test(window))
            };
            let mut snapshot = GateSnapshot {
                window,
                focus: 0,
                allowed: false,
                epoch,
                at_ms: now,
            };
            let outcome = if target {
                self.judge(window, now, &mut snapshot)
            } else {
                self.focus_kind.forget();
                Err(super::Blocked::NotTarget)
            };
            snapshot.allowed = outcome.is_ok();
            GATE.publish(snapshot);
            if self.last_verdict != Some((window, outcome)) {
                self.last_verdict = Some((window, outcome));
                if target {
                    tracing::debug!(verdict = ?outcome, "type trigger gate");
                }
            }
        }

        fn judge(
            &mut self,
            window: isize,
            now: u64,
            snapshot: &mut GateSnapshot,
        ) -> Result<(), super::Blocked> {
            let state = focus_state(window).ok_or(super::Blocked::UnknownFocus)?;
            snapshot.focus = state.focus;
            let ime = ime_state_of(if state.focus != 0 {
                state.focus
            } else {
                window
            });
            let candidate_visible = self.ime_windows.any_visible(|shown| {
                win32::is_window(shown) && win32::is_visible(win32::hwnd(shown))
            });
            let probe = &self.probe;
            let focus = self.focus_kind.get_or(state.focus, now, || {
                let pid = win32::process_id(win32::hwnd(window));
                let class = if state.focus != 0 {
                    win32::class_name(win32::hwnd(state.focus))
                } else {
                    String::new()
                };
                classify_focus(probe.focused_control_type(pid), &class)
            });
            verdict(&GateFacts {
                target: true,
                ime,
                candidate_visible,
                focus,
                caret: state.caret,
                menu: state.menu,
            })
        }
    }

    unsafe extern "system" fn on_event(
        _hook: HWINEVENTHOOK,
        event: u32,
        window: HWND,
        _object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        let window = win32::raw(window);
        let relevant = GUARD.with(|cell| {
            let Ok(mut guard) = cell.try_borrow_mut() else {
                return true;
            };
            let Some(guard) = guard.as_mut() else {
                return false;
            };
            match event {
                EVENT_OBJECT_IME_SHOW => guard.ime_windows.shown(window),
                EVENT_OBJECT_IME_HIDE => guard.ime_windows.hidden(window),
                EVENT_SYSTEM_FOREGROUND => {
                    guard.is_target.forget();
                    guard.focus_kind.forget();
                }
                _ => {}
            }
            // Focus moving between the items of the same list keeps the verdict.
            event != EVENT_OBJECT_FOCUS
                || GATE.read().is_none_or(|snapshot| snapshot.focus != window)
        });
        if relevant {
            GATE.invalidate();
            // SAFETY: no preconditions.
            request_refresh(unsafe { GetCurrentThreadId() });
        }
    }

    pub struct GuardThread {
        thread_id: u32,
        join: std::thread::JoinHandle<()>,
    }

    impl GuardThread {
        pub fn spawn(target: TargetTest) -> AppResult<Self> {
            let (ready_sender, ready_receiver) = std::sync::mpsc::channel::<Result<u32, String>>();
            let join = std::thread::Builder::new()
                .name("listrun-ime-guard".into())
                .spawn(move || run(target, ready_sender))?;
            match ready_receiver.recv() {
                Ok(Ok(thread_id)) => {
                    GATE.set_guard_thread(thread_id);
                    Ok(Self { thread_id, join })
                }
                Ok(Err(message)) => {
                    let _ = join.join();
                    Err(AppError::State(message))
                }
                Err(_) => Err(AppError::State("ime guard thread exited early".into())),
            }
        }

        pub fn stop(self) {
            // SAFETY: posting WM_QUIT to a thread we own; failure means it is gone.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            // Stopped from the guard thread itself: it ends after WM_QUIT.
            if self.join.thread().id() != std::thread::current().id() {
                let _ = self.join.join();
            }
        }
    }

    fn run(target: TargetTest, ready: std::sync::mpsc::Sender<Result<u32, String>>) {
        let mut message = MSG::default();
        // SAFETY: creates this thread's message queue before its id is published.
        unsafe {
            let _ = PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE);
        }
        GUARD.with(|cell| {
            *cell.borrow_mut() = Some(Guard {
                target,
                probe: FocusProbe::default(),
                ime_windows: ImeWindows::default(),
                is_target: Recent::default(),
                focus_kind: Recent::default(),
                last_verdict: None,
            })
        });
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        // SAFETY: out-of-context hooks need no module; events arrive on this thread.
        let hooks = unsafe {
            [
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(on_event),
                    0,
                    0,
                    flags,
                ),
                SetWinEventHook(
                    EVENT_OBJECT_FOCUS,
                    EVENT_OBJECT_FOCUS,
                    None,
                    Some(on_event),
                    0,
                    0,
                    flags,
                ),
                SetWinEventHook(
                    EVENT_OBJECT_IME_SHOW,
                    EVENT_OBJECT_IME_CHANGE,
                    None,
                    Some(on_event),
                    0,
                    0,
                    flags,
                ),
            ]
        };
        // SAFETY: a thread timer (no window) posts WM_TIMER to this queue.
        let timer = unsafe { SetTimer(None, 0, REFRESH_INTERVAL_MS, None) };
        if hooks.iter().any(|hook| hook.is_invalid()) || timer == 0 {
            // SAFETY: releasing what this thread created.
            unsafe {
                for hook in hooks.iter().filter(|hook| !hook.is_invalid()) {
                    let _ = UnhookWinEvent(*hook);
                }
                if timer != 0 {
                    let _ = KillTimer(None, timer);
                }
            }
            GUARD.with(|cell| *cell.borrow_mut() = None);
            let _ = ready.send(Err("ime guard could not hook its events".into()));
            return;
        }
        GUARD.with(|cell| {
            if let Some(guard) = cell.borrow_mut().as_mut() {
                guard.refresh();
            }
        });
        // SAFETY: no preconditions.
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        // SAFETY: standard blocking message loop; exits on WM_QUIT or error.
        unsafe {
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                if message.message == WM_GUARD_REFRESH || message.message == WM_TIMER {
                    // Coalesce queued requests into one refresh.
                    while PeekMessageW(
                        &mut message,
                        None,
                        WM_GUARD_REFRESH,
                        WM_GUARD_REFRESH,
                        PM_REMOVE,
                    )
                    .as_bool()
                    {}
                    GUARD.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut() {
                            if let Some(guard) = guard.as_mut() {
                                guard.refresh();
                            }
                        }
                    });
                    continue;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            for hook in hooks {
                let _ = UnhookWinEvent(hook);
            }
            let _ = KillTimer(None, timer);
        }
        GUARD.with(|cell| *cell.borrow_mut() = None);
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{FocusState, ImeState, TargetTest};
    use crate::error::AppResult;
    use std::sync::OnceLock;
    use std::time::Instant;

    pub fn now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    pub fn focus_state(_window: isize) -> Option<FocusState> {
        None
    }

    pub fn ime_state_of(_window: isize) -> ImeState {
        ImeState::Unknown
    }

    pub fn request_refresh(_thread_id: u32) {}

    pub struct GuardThread;

    impl GuardThread {
        pub fn spawn(_target: TargetTest) -> AppResult<Self> {
            Ok(Self)
        }

        pub fn stop(self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_list() -> GateFacts {
        GateFacts {
            target: true,
            ime: ImeState::NoIme,
            candidate_visible: false,
            focus: FocusKind::Other,
            caret: false,
            menu: false,
        }
    }

    #[test]
    fn a_list_in_a_target_window_without_ime_allows_the_trigger() {
        assert_eq!(verdict(&open_list()), Ok(()));
        let closed = GateFacts {
            ime: ImeState::Closed,
            ..open_list()
        };
        assert_eq!(verdict(&closed), Ok(()));
        // An IME that is on but in alphanumeric (英文) mode does not compose.
        let alphanumeric = GateFacts {
            ime: ImeState::Open {
                native: Some(false),
            },
            ..open_list()
        };
        assert_eq!(verdict(&alphanumeric), Ok(()));
    }

    #[test]
    fn ime_candidates_text_focus_and_unknowns_block() {
        let cases = [
            (
                GateFacts {
                    target: false,
                    ..open_list()
                },
                Blocked::NotTarget,
            ),
            (
                GateFacts {
                    ime: ImeState::Open { native: Some(true) },
                    ..open_list()
                },
                Blocked::ImeOpen,
            ),
            // Open with an unreadable mode counts as composing.
            (
                GateFacts {
                    ime: ImeState::Open { native: None },
                    ..open_list()
                },
                Blocked::ImeOpen,
            ),
            (
                GateFacts {
                    ime: ImeState::Unknown,
                    ..open_list()
                },
                Blocked::ImeUnknown,
            ),
            (
                GateFacts {
                    candidate_visible: true,
                    ..open_list()
                },
                Blocked::CandidateWindow,
            ),
            (
                GateFacts {
                    focus: FocusKind::TextInput,
                    ..open_list()
                },
                Blocked::TextFocus,
            ),
            (
                GateFacts {
                    focus: FocusKind::Unknown,
                    ..open_list()
                },
                Blocked::UnknownFocus,
            ),
            (
                GateFacts {
                    caret: true,
                    ..open_list()
                },
                Blocked::Caret,
            ),
            (
                GateFacts {
                    menu: true,
                    ..open_list()
                },
                Blocked::Menu,
            ),
        ];
        for (facts, expected) in cases {
            assert_eq!(verdict(&facts), Err(expected), "{facts:?}");
        }
    }

    #[test]
    fn ime_answers_map_to_states() {
        assert_eq!(ime_state(false, None, None), ImeState::NoIme);
        assert_eq!(ime_state(true, None, None), ImeState::Unknown);
        assert_eq!(ime_state(true, Some(0), Some(1)), ImeState::Closed);
        // Microsoft Pinyin 中文模式: IME_CMODE_NATIVE | IME_CMODE_FULLSHAPE...
        assert_eq!(
            ime_state(true, Some(1), Some(0x401)),
            ImeState::Open { native: Some(true) }
        );
        assert_eq!(
            ime_state(true, Some(1), Some(0)),
            ImeState::Open {
                native: Some(false)
            }
        );
        assert_eq!(
            ime_state(true, Some(1), None),
            ImeState::Open { native: None }
        );
    }

    #[test]
    fn focus_kind_prefers_uia_and_falls_back_to_the_class() {
        assert_eq!(
            classify_focus(Some(UIA_EDIT), "DirectUIHWND"),
            FocusKind::TextInput
        );
        assert_eq!(classify_focus(Some(UIA_DOCUMENT), ""), FocusKind::TextInput);
        // ListItem in Explorer's view.
        assert_eq!(classify_focus(Some(50007), "Edit"), FocusKind::Other);
        assert_eq!(classify_focus(None, "Edit"), FocusKind::TextInput);
        assert_eq!(classify_focus(None, "RICHEDIT50W"), FocusKind::TextInput);
        assert_eq!(classify_focus(None, "DirectUIHWND"), FocusKind::Other);
        assert_eq!(classify_focus(None, "SysListView32"), FocusKind::Other);
        assert_eq!(
            classify_focus(None, "Microsoft.UI.Content.DesktopChildSiteBridge"),
            FocusKind::Unknown
        );
    }

    #[test]
    fn snapshots_expire_by_epoch_and_age() {
        let cache = GateCache::new();
        assert_eq!(cache.read(), None);
        let snapshot = GateSnapshot {
            window: 10,
            focus: 11,
            allowed: true,
            epoch: cache.epoch(),
            at_ms: 1_000,
        };
        cache.publish(snapshot);
        let read = cache.read().unwrap();
        assert!(read.is_fresh(cache.epoch(), 1_000 + GATE_TTL_MS));
        assert!(!read.is_fresh(cache.epoch(), 1_001 + GATE_TTL_MS));
        cache.invalidate();
        assert!(!read.is_fresh(cache.epoch(), 1_000));
        // The hook never waits: a held lock reads as "no verdict".
        let held = cache.snapshot.lock().unwrap();
        assert_eq!(cache.read(), None);
        drop(held);
        cache.clear();
        assert_eq!(cache.read(), None);
    }

    #[test]
    fn ime_windows_and_recent_values_are_bounded() {
        let mut windows = ImeWindows::default();
        windows.shown(5);
        windows.shown(5);
        windows.shown(0);
        assert!(windows.any_visible(|_| true));
        windows.hidden(5);
        assert!(!windows.any_visible(|_| true));
        windows.shown(7);
        assert!(!windows.any_visible(|window| window != 7));

        let mut recent: Recent<isize, bool> = Recent::default();
        let mut calls = 0;
        assert!(recent.get_or(1, 0, || {
            calls += 1;
            true
        }));
        assert!(recent.get_or(1, CLASSIFY_TTL_MS, || unreachable!()));
        assert!(!recent.get_or(2, CLASSIFY_TTL_MS, || false));
        assert!(recent.get_or(2, 3 * CLASSIFY_TTL_MS, || true));
        recent.forget();
        assert!(!recent.get_or(2, 3 * CLASSIFY_TTL_MS, || false));
        assert_eq!(calls, 1);
    }

    #[cfg(windows)]
    #[test]
    fn guard_thread_publishes_a_verdict_and_stops_cleanly() {
        let _serial = crate::trigger::typed::TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let asked = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&asked);
        let guard = GuardThread::spawn(Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            false
        }))
        .unwrap();
        assert_ne!(GATE.guard_thread(), 0);
        let snapshot = GATE.read().expect("a verdict right after start");
        assert!(!snapshot.allowed);
        // A refresh request from the hook side is answered with a new verdict.
        let asked_before = asked.load(Ordering::SeqCst);
        GATE.invalidate();
        request_refresh();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while GATE
            .read()
            .is_none_or(|snapshot| snapshot.epoch != GATE.epoch())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            GATE.read().map(|snapshot| snapshot.epoch),
            Some(GATE.epoch())
        );
        assert!(asked.load(Ordering::SeqCst) >= asked_before);
        guard.stop();
        assert_eq!(GATE.guard_thread(), 0);
        assert_eq!(GATE.read(), None);
    }
}
