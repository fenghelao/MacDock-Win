//! Foreground-window context service.
//!
//! A dedicated thread listens to `EVENT_SYSTEM_FOREGROUND` / `EVENT_OBJECT_FOCUS`
//! through `SetWinEventHook(WINEVENT_OUTOFCONTEXT)` — no DLL, no injection and
//! no keyboard hook — and only *classifies* windows (Explorer, legacy `#32770`
//! file dialog, CommonItemDialog, other, incompatible). Business logic lives in
//! `quick_switch`. Our own windows are never recorded as context, so showing a
//! Listrun popup cannot start a focus ping-pong with the target dialog.

use crate::compat::{CompatStore, Rule, Support};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// How many recently activated Explorer windows are remembered.
const EXPLORER_HISTORY: usize = 8;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Explorer,
    LegacyDialog,
    CommonItemDialog,
    Other,
    Incompatible,
    Own,
}

impl WindowKind {
    pub fn is_file_dialog(self) -> bool {
        matches!(
            self,
            WindowKind::LegacyDialog | WindowKind::CommonItemDialog
        )
    }
}

/// Raw facts gathered from Win32 for one top-level window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowFacts {
    pub hwnd: isize,
    pub class_name: String,
    /// Lower-case process image file name, e.g. `notepad.exe`.
    pub exe_name: String,
    pub own_process: bool,
    /// Descendant `DUIViewWndClassName` (Vista+ CommonItemDialog).
    pub has_dui_view: bool,
    /// Descendant `SHELLDLL_DefView` (any shell browser view).
    pub has_shell_view: bool,
    /// Target runs at a higher integrity level than we do (UIPI blocks input).
    pub uipi_blocked: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ForegroundContext {
    pub hwnd: isize,
    pub kind: WindowKind,
    pub class_name: String,
    pub exe_name: String,
    pub uipi_blocked: bool,
}

pub const EXPLORER_CLASSES: [&str; 2] = ["CabinetWClass", "ExploreWClass"];
pub const DIALOG_CLASS: &str = "#32770";

/// Pure classification of a window from its facts and compat rule.
pub fn classify(facts: &WindowFacts, rule: Option<&Rule>) -> WindowKind {
    if facts.own_process {
        return WindowKind::Own;
    }
    if rule.is_some_and(|rule| rule.support == Support::Unsupported) {
        return WindowKind::Incompatible;
    }
    if EXPLORER_CLASSES.contains(&facts.class_name.as_str()) {
        return WindowKind::Explorer;
    }
    if facts.class_name == DIALOG_CLASS {
        if facts.has_dui_view {
            return WindowKind::CommonItemDialog;
        }
        if facts.has_shell_view {
            return WindowKind::LegacyDialog;
        }
    }
    WindowKind::Other
}

pub fn to_context(facts: &WindowFacts, rule: Option<&Rule>) -> ForegroundContext {
    ForegroundContext {
        hwnd: facts.hwnd,
        kind: classify(facts, rule),
        class_name: facts.class_name.clone(),
        exe_name: facts.exe_name.clone(),
        uipi_blocked: facts.uipi_blocked,
    }
}

/// UIPI blocks messages and UIA writes into higher-integrity windows. An
/// unreadable target token is treated as blocked so we degrade loudly.
pub fn uipi_blocked(own_level: Option<u32>, target_level: Option<u32>) -> bool {
    match (own_level, target_level) {
        (Some(own), Some(target)) => target > own,
        (_, None) => true,
        (None, Some(_)) => false,
    }
}

/// Last external foreground window plus an MRU of Explorer windows.
#[derive(Debug, Default)]
pub struct ContextTracker {
    current: Option<ForegroundContext>,
    explorers: VecDeque<isize>,
}

impl ContextTracker {
    /// Records a foreground change. Returns `false` when ignored (own window or
    /// a duplicate event for the window that is already current).
    pub fn observe(&mut self, context: ForegroundContext) -> bool {
        if context.kind == WindowKind::Own {
            return false;
        }
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.hwnd == context.hwnd && current.kind == context.kind)
        {
            return false;
        }
        if context.kind == WindowKind::Explorer {
            self.explorers.retain(|hwnd| *hwnd != context.hwnd);
            self.explorers.push_front(context.hwnd);
            self.explorers.truncate(EXPLORER_HISTORY);
        }
        self.current = Some(context);
        true
    }

    pub fn current(&self) -> Option<&ForegroundContext> {
        self.current.as_ref()
    }

    pub fn current_hwnd(&self) -> Option<isize> {
        self.current.as_ref().map(|current| current.hwnd)
    }

    /// Most recently activated Explorer windows first.
    pub fn recent_explorers(&self) -> Vec<isize> {
        self.explorers.iter().copied().collect()
    }

    pub fn forget(&mut self, hwnd: isize) {
        self.explorers.retain(|candidate| *candidate != hwnd);
        if self.current_hwnd() == Some(hwnd) {
            self.current = None;
        }
    }
}

/// Merges the event-driven MRU with a z-order scan, dropping dead windows.
pub fn explorer_candidates(
    recent: &[isize],
    z_order: &[isize],
    is_alive: impl Fn(isize) -> bool,
) -> Vec<isize> {
    let mut candidates: Vec<isize> = Vec::new();
    for hwnd in recent.iter().chain(z_order) {
        if !candidates.contains(hwnd) && is_alive(*hwnd) {
            candidates.push(*hwnd);
        }
    }
    candidates
}

/// Gathers classification facts for any top-level window (diagnostics/tests).
pub fn inspect_window(hwnd: isize) -> Option<WindowFacts> {
    platform::window_facts(hwnd)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ContextStatus {
    pub running: bool,
    pub current: Option<ForegroundContext>,
    pub tracked_explorers: usize,
}

/// Owns the WinEvent thread and the shared tracker.
pub struct WinContextService {
    tracker: Arc<Mutex<ContextTracker>>,
    compat: Arc<CompatStore>,
    thread: Mutex<Option<platform::EventThread>>,
}

impl WinContextService {
    pub fn new(compat: Arc<CompatStore>) -> Self {
        Self {
            tracker: Arc::new(Mutex::new(ContextTracker::default())),
            compat,
            thread: Mutex::new(None),
        }
    }

    /// Starts the WinEvent thread (idempotent).
    pub fn start(&self) -> crate::error::AppResult<()> {
        let mut thread = self.lock_thread();
        if thread.is_none() {
            *thread = Some(platform::EventThread::spawn(
                Arc::clone(&self.tracker),
                Arc::clone(&self.compat),
            )?);
        }
        Ok(())
    }

    /// Stops the thread and unhooks all WinEvents (idempotent).
    pub fn stop(&self) {
        if let Some(thread) = self.lock_thread().take() {
            thread.stop();
        }
    }

    pub fn is_running(&self) -> bool {
        self.lock_thread().is_some()
    }

    /// Classifies the real foreground window now, falling back to the last
    /// external context when one of our own windows is in front.
    pub fn foreground(&self) -> Option<ForegroundContext> {
        let live = platform::foreground_facts()
            .map(|facts| to_context(&facts, self.rule_for(&facts).as_ref()));
        match live {
            Some(context) if context.kind != WindowKind::Own => {
                self.lock_tracker().observe(context.clone());
                Some(context)
            }
            _ => self.lock_tracker().current().cloned(),
        }
    }

    /// Re-classifies a specific window (e.g. a dialog captured earlier).
    pub fn describe(&self, hwnd: isize) -> Option<ForegroundContext> {
        platform::window_facts(hwnd).map(|facts| to_context(&facts, self.rule_for(&facts).as_ref()))
    }

    /// Live Explorer windows, most recently used first.
    pub fn explorer_windows(&self) -> Vec<isize> {
        let recent = self.lock_tracker().recent_explorers();
        let candidates = explorer_candidates(
            &recent,
            &platform::explorer_z_order(),
            platform::is_explorer,
        );
        let mut tracker = self.lock_tracker();
        for stale in recent.iter().filter(|hwnd| !candidates.contains(hwnd)) {
            tracker.forget(*stale);
        }
        candidates
    }

    pub fn status(&self) -> ContextStatus {
        let tracker = self.lock_tracker();
        ContextStatus {
            running: self.is_running(),
            current: tracker.current().cloned(),
            tracked_explorers: tracker.recent_explorers().len(),
        }
    }

    fn rule_for(&self, facts: &WindowFacts) -> Option<Rule> {
        self.compat.resolve(&facts.exe_name, &facts.class_name)
    }

    fn lock_tracker(&self) -> std::sync::MutexGuard<'_, ContextTracker> {
        match self.tracker.lock() {
            Ok(tracker) => tracker,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_thread(&self) -> std::sync::MutexGuard<'_, Option<platform::EventThread>> {
        match self.thread.lock() {
            Ok(thread) => thread,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl Drop for WinContextService {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    //! Small, message-free Win32 helpers shared by the M4 modules.

    use windows::core::BOOL;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, GetClassNameW, GetDlgCtrlID, GetWindowThreadProcessId, IsWindow,
        IsWindowVisible,
    };

    pub fn hwnd(value: isize) -> HWND {
        HWND(value as *mut core::ffi::c_void)
    }

    pub fn raw(hwnd: HWND) -> isize {
        hwnd.0 as isize
    }

    pub fn is_window(value: isize) -> bool {
        // SAFETY: IsWindow accepts any handle value.
        value != 0 && unsafe { IsWindow(Some(hwnd(value))) }.as_bool()
    }

    pub fn class_name(window: HWND) -> String {
        let mut buffer = [0u16; 256];
        // SAFETY: the buffer outlives the call; length is passed by the wrapper.
        let length = unsafe { GetClassNameW(window, &mut buffer) };
        String::from_utf16_lossy(&buffer[..length.max(0) as usize])
    }

    pub fn control_id(window: HWND) -> i32 {
        // SAFETY: returns 0 for invalid handles.
        unsafe { GetDlgCtrlID(window) }
    }

    pub fn is_enabled(window: HWND) -> bool {
        // SAFETY: no preconditions.
        unsafe { IsWindowEnabled(window) }.as_bool()
    }

    pub fn is_visible(window: HWND) -> bool {
        // SAFETY: no preconditions.
        unsafe { IsWindowVisible(window) }.as_bool()
    }

    pub fn process_id(window: HWND) -> u32 {
        let mut pid = 0u32;
        // SAFETY: pid is a valid out pointer for the duration of the call.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        pid
    }

    pub fn own_process_id() -> u32 {
        // SAFETY: no preconditions.
        unsafe { GetCurrentProcessId() }
    }

    /// All descendants of `parent` (EnumChildWindows recurses and sends no messages).
    pub fn descendants(parent: HWND) -> Vec<HWND> {
        unsafe extern "system" fn collect(child: HWND, state: LPARAM) -> BOOL {
            // SAFETY: `state` is the &mut Vec passed below, alive for the enumeration.
            let children = unsafe { &mut *(state.0 as *mut Vec<HWND>) };
            children.push(child);
            BOOL::from(children.len() < 4096)
        }
        let mut children: Vec<HWND> = Vec::new();
        // SAFETY: the callback only touches `children`, which outlives the call.
        unsafe {
            let _ = EnumChildWindows(
                Some(parent),
                Some(collect),
                LPARAM(&mut children as *mut Vec<HWND> as isize),
            );
        }
        children
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by an Open* call and is closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    pub fn exe_name(pid: u32) -> Option<String> {
        // SAFETY: handle ownership is transferred to OwnedHandle.
        let process = OwnedHandle(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?
        });
        let mut buffer = vec![0u16; 1024];
        let mut length = buffer.len() as u32;
        // SAFETY: buffer/length describe a valid writable region.
        unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
            .ok()?;
        }
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        std::path::Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
    }

    fn token_integrity(process: HANDLE) -> Option<u32> {
        let mut token = HANDLE::default();
        // SAFETY: token is a valid out pointer; closed by OwnedHandle.
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()? };
        let token = OwnedHandle(token);
        let mut needed = 0u32;
        // SAFETY: size query with a null buffer is the documented pattern.
        let _ = unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, None, 0, &mut needed) };
        if needed == 0 {
            return None;
        }
        let mut buffer = vec![0u8; needed as usize];
        // SAFETY: buffer has `needed` bytes; the result is a TOKEN_MANDATORY_LABEL.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenIntegrityLevel,
                Some(buffer.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
            .ok()?;
            let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return None;
            }
            Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    }

    pub fn own_integrity() -> Option<u32> {
        // SAFETY: the pseudo handle needs no closing.
        token_integrity(unsafe { GetCurrentProcess() })
    }

    pub fn process_integrity(pid: u32) -> Option<u32> {
        // SAFETY: handle ownership is transferred to OwnedHandle.
        let process = OwnedHandle(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?
        });
        token_integrity(process.0)
    }
}

#[cfg(windows)]
mod platform {
    use super::win32;
    use super::{to_context, ContextTracker, WindowFacts, EXPLORER_CLASSES};
    use crate::compat::CompatStore;
    use crate::error::{AppError, AppResult};
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex, OnceLock};
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EnumWindows, GetAncestor, GetForegroundWindow, GetMessageW,
        IsWindowVisible, PeekMessageW, PostThreadMessageW, TranslateMessage, EVENT_OBJECT_FOCUS,
        EVENT_SYSTEM_FOREGROUND, GA_ROOT, MSG, PM_NOREMOVE, WINEVENT_OUTOFCONTEXT,
        WINEVENT_SKIPOWNPROCESS, WM_QUIT, WM_USER,
    };

    struct Sink {
        tracker: Arc<Mutex<ContextTracker>>,
        compat: Arc<CompatStore>,
    }

    thread_local! {
        // WinEvent callbacks run on the hooking thread's message loop, so the
        // sink never crosses threads.
        static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
    }

    fn own_integrity() -> Option<u32> {
        static LEVEL: OnceLock<Option<u32>> = OnceLock::new();
        *LEVEL.get_or_init(win32::own_integrity)
    }

    pub fn window_facts(value: isize) -> Option<WindowFacts> {
        if !win32::is_window(value) {
            return None;
        }
        let window = win32::hwnd(value);
        let class_name = win32::class_name(window);
        let pid = win32::process_id(window);
        let own_process = pid == win32::own_process_id();
        let (mut has_dui_view, mut has_shell_view) = (false, false);
        if class_name == super::DIALOG_CLASS {
            for child in win32::descendants(window) {
                match win32::class_name(child).as_str() {
                    "DUIViewWndClassName" => has_dui_view = true,
                    "SHELLDLL_DefView" => has_shell_view = true,
                    _ => {}
                }
            }
        }
        Some(WindowFacts {
            hwnd: value,
            class_name,
            exe_name: win32::exe_name(pid).unwrap_or_default(),
            own_process,
            has_dui_view,
            has_shell_view,
            uipi_blocked: !own_process
                && super::uipi_blocked(own_integrity(), win32::process_integrity(pid)),
        })
    }

    pub fn foreground_facts() -> Option<WindowFacts> {
        // SAFETY: no preconditions.
        let foreground = unsafe { GetForegroundWindow() };
        window_facts(win32::raw(foreground))
    }

    pub fn is_explorer(value: isize) -> bool {
        win32::is_window(value)
            && EXPLORER_CLASSES.contains(&win32::class_name(win32::hwnd(value)).as_str())
    }

    /// Visible Explorer frames in z-order (topmost first).
    pub fn explorer_z_order() -> Vec<isize> {
        unsafe extern "system" fn collect(window: HWND, state: LPARAM) -> BOOL {
            // SAFETY: `state` is the &mut Vec passed below.
            let found = unsafe { &mut *(state.0 as *mut Vec<isize>) };
            // SAFETY: no preconditions.
            let visible = unsafe { IsWindowVisible(window) }.as_bool();
            if visible && EXPLORER_CLASSES.contains(&win32::class_name(window).as_str()) {
                found.push(win32::raw(window));
            }
            BOOL::from(true)
        }
        let mut found: Vec<isize> = Vec::new();
        // SAFETY: the callback only touches `found`, which outlives the call.
        unsafe {
            let _ = EnumWindows(
                Some(collect),
                LPARAM(&mut found as *mut Vec<isize> as isize),
            );
        }
        found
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
        if window.0.is_null() {
            return;
        }
        let root = if event == EVENT_OBJECT_FOCUS {
            // SAFETY: GetAncestor tolerates stale handles.
            let root = unsafe { GetAncestor(window, GA_ROOT) };
            // SAFETY: no preconditions.
            if root != unsafe { GetForegroundWindow() } {
                return;
            }
            root
        } else {
            window
        };
        SINK.with(|cell| {
            let guard = cell.borrow();
            let Some(sink) = guard.as_ref() else { return };
            let already_current = sink
                .tracker
                .lock()
                .is_ok_and(|tracker| tracker.current_hwnd() == Some(win32::raw(root)));
            // Cheap early-out: focus moving inside the current window.
            if already_current {
                return;
            }
            let Some(facts) = window_facts(win32::raw(root)) else {
                return;
            };
            let rule = sink.compat.resolve(&facts.exe_name, &facts.class_name);
            let context = to_context(&facts, rule.as_ref());
            if let Ok(mut tracker) = sink.tracker.lock() {
                tracker.observe(context);
            };
        });
    }

    pub struct EventThread {
        thread_id: u32,
        join: std::thread::JoinHandle<()>,
    }

    impl EventThread {
        pub fn spawn(
            tracker: Arc<Mutex<ContextTracker>>,
            compat: Arc<CompatStore>,
        ) -> AppResult<Self> {
            let (ready_sender, ready_receiver) = std::sync::mpsc::channel::<Result<u32, String>>();
            let join = std::thread::Builder::new()
                .name("listrun-win-context".into())
                .spawn(move || run(tracker, compat, ready_sender))?;
            match ready_receiver.recv() {
                Ok(Ok(thread_id)) => Ok(Self { thread_id, join }),
                Ok(Err(message)) => {
                    let _ = join.join();
                    Err(AppError::State(message))
                }
                Err(_) => Err(AppError::State("context thread exited early".into())),
            }
        }

        pub fn stop(self) {
            // SAFETY: posting WM_QUIT to a thread we own; failure means it is gone.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = self.join.join();
        }
    }

    fn run(
        tracker: Arc<Mutex<ContextTracker>>,
        compat: Arc<CompatStore>,
        ready: std::sync::mpsc::Sender<Result<u32, String>>,
    ) {
        let mut message = MSG::default();
        // SAFETY: forces creation of this thread's message queue before we
        // publish the thread id, so PostThreadMessageW(WM_QUIT) cannot be lost.
        unsafe {
            let _ = PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE);
        }
        SINK.with(|sink| *sink.borrow_mut() = Some(Sink { tracker, compat }));
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        // SAFETY: out-of-context hooks need no module handle; the callback is
        // a plain function and events are delivered on this thread.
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
            ]
        };
        if hooks.iter().any(|hook| hook.is_invalid()) {
            for hook in hooks.iter().filter(|hook| !hook.is_invalid()) {
                // SAFETY: unhooking a hook this thread installed.
                let _ = unsafe { UnhookWinEvent(*hook) };
            }
            let _ = ready.send(Err("SetWinEventHook failed".into()));
            return;
        }
        // SAFETY: no preconditions.
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        // SAFETY: standard blocking message loop; exits on WM_QUIT or error.
        unsafe {
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            for hook in hooks {
                let _ = UnhookWinEvent(hook);
            }
        }
        SINK.with(|sink| *sink.borrow_mut() = None);
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{ContextTracker, WindowFacts};
    use crate::compat::CompatStore;
    use crate::error::AppResult;
    use std::sync::{Arc, Mutex};

    pub fn window_facts(_value: isize) -> Option<WindowFacts> {
        None
    }

    pub fn foreground_facts() -> Option<WindowFacts> {
        None
    }

    pub fn is_explorer(_value: isize) -> bool {
        false
    }

    pub fn explorer_z_order() -> Vec<isize> {
        Vec::new()
    }

    pub struct EventThread;

    impl EventThread {
        pub fn spawn(
            _tracker: Arc<Mutex<ContextTracker>>,
            _compat: Arc<CompatStore>,
        ) -> AppResult<Self> {
            Ok(Self)
        }

        pub fn stop(self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::default_rules;

    fn facts(class_name: &str) -> WindowFacts {
        WindowFacts {
            hwnd: 100,
            class_name: class_name.into(),
            exe_name: "notepad.exe".into(),
            ..Default::default()
        }
    }

    fn context(hwnd: isize, kind: WindowKind) -> ForegroundContext {
        ForegroundContext {
            hwnd,
            kind,
            class_name: String::new(),
            exe_name: String::new(),
            uipi_blocked: false,
        }
    }

    #[test]
    fn classifies_explorer_dialogs_and_plain_windows() {
        let rules = default_rules();
        let rule = |facts: &WindowFacts| {
            crate::compat::resolve(&rules, &facts.exe_name, &facts.class_name).cloned()
        };
        let explorer = facts("CabinetWClass");
        assert_eq!(
            classify(&explorer, rule(&explorer).as_ref()),
            WindowKind::Explorer
        );

        let mut modern = facts("#32770");
        modern.has_dui_view = true;
        modern.has_shell_view = true;
        assert_eq!(
            classify(&modern, rule(&modern).as_ref()),
            WindowKind::CommonItemDialog
        );

        let mut legacy = facts("#32770");
        legacy.has_shell_view = true;
        assert_eq!(
            classify(&legacy, rule(&legacy).as_ref()),
            WindowKind::LegacyDialog
        );

        // A message box is a #32770 without a shell view.
        let message_box = facts("#32770");
        assert_eq!(
            classify(&message_box, rule(&message_box).as_ref()),
            WindowKind::Other
        );

        let qt = facts("Qt5QWindowIcon");
        assert_eq!(classify(&qt, rule(&qt).as_ref()), WindowKind::Incompatible);

        let mut own = facts("#32770");
        own.own_process = true;
        own.has_dui_view = true;
        assert_eq!(classify(&own, None), WindowKind::Own);
        assert!(WindowKind::LegacyDialog.is_file_dialog());
        assert!(!WindowKind::Explorer.is_file_dialog());
    }

    #[test]
    fn uipi_is_blocked_for_higher_or_unknown_integrity() {
        const MEDIUM: u32 = 0x2000;
        const HIGH: u32 = 0x3000;
        assert!(!uipi_blocked(Some(MEDIUM), Some(MEDIUM)));
        assert!(uipi_blocked(Some(MEDIUM), Some(HIGH)));
        assert!(!uipi_blocked(Some(HIGH), Some(MEDIUM)));
        assert!(uipi_blocked(Some(MEDIUM), None));
        assert!(!uipi_blocked(None, Some(MEDIUM)));
    }

    #[test]
    fn tracker_ignores_own_windows_and_duplicate_events() {
        let mut tracker = ContextTracker::default();
        assert!(tracker.observe(context(1, WindowKind::CommonItemDialog)));
        // Our popup taking focus must not replace the dialog as context.
        assert!(!tracker.observe(context(99, WindowKind::Own)));
        assert_eq!(tracker.current_hwnd(), Some(1));
        assert!(!tracker.observe(context(1, WindowKind::CommonItemDialog)));
        assert!(tracker.observe(context(2, WindowKind::Other)));
        assert_eq!(tracker.current_hwnd(), Some(2));
    }

    #[test]
    fn tracker_keeps_a_bounded_explorer_mru() {
        let mut tracker = ContextTracker::default();
        for hwnd in 1..=10 {
            tracker.observe(context(hwnd, WindowKind::Explorer));
        }
        tracker.observe(context(50, WindowKind::Other));
        tracker.observe(context(3, WindowKind::Explorer));
        let recent = tracker.recent_explorers();
        assert_eq!(recent.len(), EXPLORER_HISTORY);
        assert_eq!(recent[..3], [3, 10, 9]);
        tracker.forget(10);
        assert_eq!(tracker.recent_explorers()[..2], [3, 9]);
        tracker.forget(3);
        assert_eq!(tracker.current_hwnd(), None);
    }

    #[test]
    fn explorer_candidates_prefer_mru_then_z_order_without_dead_windows() {
        let candidates = explorer_candidates(&[5, 7, 9], &[9, 11, 5, 13], |hwnd| hwnd != 7);
        assert_eq!(candidates, vec![5, 9, 11, 13]);
    }

    #[cfg(windows)]
    #[test]
    fn service_starts_and_stops_the_winevent_thread() {
        let directory = tempfile::tempdir().unwrap();
        let service = WinContextService::new(Arc::new(CompatStore::new(directory.path())));
        service.start().unwrap();
        service.start().unwrap();
        assert!(service.is_running());
        service.stop();
        assert!(!service.is_running());
        service.start().unwrap();
        assert!(service.status().running);
    }

    #[cfg(windows)]
    #[test]
    fn own_process_integrity_is_readable() {
        let level = win32::own_integrity();
        assert!(level.is_some_and(|level| level >= 0x1000));
        assert!(!uipi_blocked(
            level,
            win32::process_integrity(win32::own_process_id())
        ));
    }
}
