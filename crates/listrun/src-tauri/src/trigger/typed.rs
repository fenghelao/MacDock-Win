//! The repository's only keyboard hook, shared by the M4.3 type-to-filter
//! trigger and the M4.4 double-Ctrl trigger ([`super::double_ctrl`]).
//!
//! Hard rules (design §1 and §4, `SECURITY.md`):
//!
//! * One `WH_KEYBOARD_LL` hook exists only while at least one of the two
//!   switches is on (both on by default). [`KeyboardHook::apply`] installs
//!   it, re-targets it and removes it live; with both switches off, the
//!   application is back to zero hooks. No DLL, no injection: a low-level
//!   hook runs in our own process. The two features share the one callback
//!   and are switched independently.
//! * The hook is a *trigger*, never a text channel. M4.3 recognises the first
//!   printable key typed while an Explorer window or a supported file dialog
//!   is in front and the IME gate (`ime_guard`) allows it, swallows that key
//!   and posts it to the dispatcher thread, which opens the M4.1/M4.2 popup
//!   with the key as its seed. Keys typed in the few hundred milliseconds
//!   before the popup has the focus follow the same path (so nothing lands
//!   twice or in the wrong window). M4.4 only times the presses of Ctrl
//!   itself (one side, two timestamps), never swallows anything and posts a
//!   bare "double Ctrl" to the dispatcher. Every other key is passed on at
//!   once, looked at only by its virtual-key code; **no key is ever
//!   buffered, logged or written to disk**.
//! * The callback makes no COM/UIA call, no file or network IO, no logging
//!   and sends no message (a slow callback is silently unhooked by Windows,
//!   pitfall #1): it reads the cached gate, calls a few message-free user32
//!   functions and `PostThreadMessageW`.
//! * Fail-open (pitfall #2): no verdict, a stale verdict, a busy lock, a
//!   failed post or a panic pass the key on untouched. A popup that cannot
//!   open types the swallowed keys back into the window they were meant for.

use super::double_ctrl::{DoubleCtrl, Stroke};
use crate::error::{AppError, AppResult};
use crate::ime_guard::{FocusState, GateSnapshot, TargetTest};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Keys typed this soon after the trigger (while the target window is still
/// in front) join the seed instead of reaching the target.
pub const PENDING_MS: u64 = 400;
/// `dwExtraInfo` of the input we replay ourselves; the hook ignores it.
pub const OWN_INPUT_MARK: usize = 0x4C53_5452;
/// Callbacks slower than this are counted (design §5: P99 ≤ 1 ms).
pub const SLOW_CALLBACK_US: u64 = 1_000;
/// Backspace typed before the popup had the focus (removes one seed char).
pub const BACKSPACE: char = '\u{8}';

const VK_BACK: u32 = 0x08;
const VK_SPACE: u32 = 0x20;
const VK_PROCESSKEY: u32 = 0xE5;
const VK_PACKET: u32 = 0xE7;

/// A key the hook handed over: the seed (`first`) or one that followed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedKey {
    pub window: isize,
    pub text: String,
    pub first: bool,
}

/// What the hook hands over to the dispatcher thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    /// M4.3: a key for the filter popup.
    Typed(TypedKey),
    /// M4.4: Ctrl was tapped twice while `window` was in front.
    DoubleCtrl { window: isize },
}

/// Receives hook events on the dispatcher thread (in typing order).
pub type HookSink = Arc<dyn Fn(HookEvent) + Send + Sync>;

/// What the one keyboard hook is wanted for; each part has its own switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HookFeatures {
    /// M4.3 type-to-filter.
    pub typed: bool,
    /// M4.4 double Ctrl: the maximum interval between the two presses
    /// (`None`: off).
    pub double_ctrl_ms: Option<u32>,
}

impl HookFeatures {
    /// The hook is needed at all.
    pub fn any(&self) -> bool {
        self.typed || self.double_ctrl_ms.is_some()
    }
}

/// Text of one key: one or two UTF-16 units (a surrogate pair), no heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyText {
    units: [u16; 2],
}

impl KeyText {
    pub fn from_units(units: &[u16]) -> Option<Self> {
        match *units {
            [single] if single != 0 => Some(Self { units: [single, 0] }),
            [high, low] if high != 0 && low != 0 => Some(Self { units: [high, low] }),
            _ => None,
        }
    }

    pub fn backspace() -> Self {
        Self {
            units: [BACKSPACE as u16, 0],
        }
    }

    fn units(&self) -> &[u16] {
        if self.units[1] == 0 {
            &self.units[..1]
        } else {
            &self.units
        }
    }

    /// Visible text: no control character and, unless `space` is allowed,
    /// no whitespace (a filter query does not start with a blank).
    pub fn is_printable(&self, space: bool) -> bool {
        let text = String::from_utf16_lossy(self.units());
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(character), None) => {
                !character.is_control()
                    && character != char::REPLACEMENT_CHARACTER
                    && (space || !character.is_whitespace())
            }
            _ => false,
        }
    }

    pub fn packed(&self) -> u32 {
        u32::from(self.units[0]) | (u32::from(self.units[1]) << 16)
    }

    pub fn unpack(packed: u32) -> Option<Self> {
        let high = (packed >> 16) as u16;
        let low = packed as u16;
        if high == 0 {
            Self::from_units(&[low])
        } else {
            Self::from_units(&[low, high])
        }
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(self.units())
    }
}

/// One low-level keyboard event (the fields of `KBDLLHOOKSTRUCT` we use).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk: u32,
    pub scan: u32,
    pub down: bool,
    /// `WM_SYSKEYDOWN` / `WM_SYSKEYUP` (Alt held, F10).
    pub system: bool,
    pub extra: usize,
    /// `LLKHF_INJECTED`: synthesised by `SendInput`.
    pub injected: bool,
    /// Event time in milliseconds (wraps).
    pub time_ms: u32,
}

impl KeyEvent {
    /// What the double-Ctrl machine sees of the event.
    pub fn stroke(&self) -> Stroke {
        Stroke {
            vk: self.vk,
            down: self.down,
            injected: self.injected,
            time_ms: self.time_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub win: bool,
}

impl Modifiers {
    fn any(&self) -> bool {
        self.ctrl || self.alt || self.win
    }
}

/// What the hook may ask the system — all cheap and message-free.
pub trait KeyEnv {
    fn foreground(&self) -> isize;
    fn focus(&self, window: isize) -> Option<FocusState>;
    fn modifiers(&self) -> Modifiers;
    /// Text the key types in `window`'s keyboard layout, computed without
    /// touching any dead-key state; `None` for dead and non-character keys.
    fn text(&self, window: isize, vk: u32, scan: u32) -> Option<KeyText>;
    fn now_ms(&self) -> u64;
}

/// What the callback does with one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Pass,
    /// A modifier or IME key was released (the usual 中/英 toggles): pass it
    /// and have the gate re-checked.
    PassAndRefresh,
    /// The release of a key whose press was swallowed.
    Swallow,
    /// Swallow and post to the dispatcher.
    Trigger {
        window: isize,
        text: KeyText,
        first: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    window: isize,
    until_ms: u64,
}

/// Hook-thread state: the open trigger window and which presses were
/// swallowed (to swallow their releases). Holds no key text.
#[derive(Debug, Default)]
pub struct HookState {
    pending: Option<Pending>,
    held: [u64; 4],
    held_window: isize,
}

impl HookState {
    fn hold(&mut self, vk: u32, window: isize) {
        let vk = (vk & 0xFF) as usize;
        self.held[vk / 64] |= 1 << (vk % 64);
        self.held_window = window;
    }

    fn release(&mut self, vk: u32) -> bool {
        let vk = (vk & 0xFF) as usize;
        let bit = 1 << (vk % 64);
        let held = self.held[vk / 64] & bit != 0;
        self.held[vk / 64] &= !bit;
        held
    }

    /// The trigger could not be posted: forget it so the key is not lost.
    pub fn cancel(&mut self, vk: u32) {
        self.pending = None;
        self.release(vk);
    }
}

/// Modifier and IME keys: never a trigger; their release refreshes the gate.
pub fn is_gate_key(vk: u32) -> bool {
    matches!(
        vk,
        0x10..=0x12 // Shift, Ctrl, Alt
            | 0x14 // Caps Lock
            | 0x15..=0x1A // Kana/Hangul, IME on, Junja, Final, Hanja/Kanji, IME off
            | 0x1C..=0x1F // Convert, NonConvert, Accept, ModeChange
            | 0x5B | 0x5C // Windows keys
            | 0xA0..=0xA5 // left/right Shift, Ctrl, Alt
            | 0xF0..=0xF6 // OEM IME keys (Japanese keyboards)
    )
}

/// Keys that may start a query: letters, digits, numpad digits/operators and
/// OEM punctuation. Space, Enter, navigation and function keys never do.
pub fn is_first_key_candidate(vk: u32) -> bool {
    matches!(
        vk,
        0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6B | 0x6D..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2
    )
}

/// The whole per-event decision (pure; the callback supplies the system).
pub fn decide(
    state: &mut HookState,
    event: &KeyEvent,
    gate: Option<GateSnapshot>,
    epoch: u64,
    env: &dyn KeyEnv,
) -> Decision {
    if event.extra == OWN_INPUT_MARK {
        return Decision::Pass;
    }
    let vk = event.vk;
    if !event.down {
        if state.release(vk) && env.foreground() == state.held_window {
            return Decision::Swallow;
        }
        return if is_gate_key(vk) {
            Decision::PassAndRefresh
        } else {
            Decision::Pass
        };
    }
    if vk == VK_PROCESSKEY || vk == VK_PACKET || is_gate_key(vk) {
        return Decision::Pass;
    }
    let window = env.foreground();
    if window == 0 {
        return Decision::Pass;
    }
    let now = env.now_ms();
    if let Some(pending) = state.pending {
        if pending.window == window && now <= pending.until_ms {
            if event.system || env.modifiers().any() {
                return Decision::Pass;
            }
            let text = if vk == VK_BACK {
                Some(KeyText::backspace())
            } else {
                env.text(window, vk, event.scan)
                    .filter(|text| text.is_printable(true))
            };
            let Some(text) = text else {
                return Decision::Pass;
            };
            state.pending = Some(Pending {
                window,
                until_ms: now + PENDING_MS,
            });
            state.hold(vk, window);
            return Decision::Trigger {
                window,
                text,
                first: false,
            };
        }
        state.pending = None;
    }
    if event.system || vk == VK_SPACE || !is_first_key_candidate(vk) || env.modifiers().any() {
        return Decision::Pass;
    }
    let Some(gate) = gate else {
        return Decision::Pass;
    };
    if !gate.allowed || gate.window != window || !gate.is_fresh(epoch, now) {
        return Decision::Pass;
    }
    let Some(focus) = env.focus(window) else {
        return Decision::Pass;
    };
    if focus.focus != gate.focus || focus.caret || focus.menu {
        return Decision::Pass;
    }
    let Some(text) = env
        .text(window, vk, event.scan)
        .filter(|text| text.is_printable(false))
    else {
        return Decision::Pass;
    };
    state.pending = Some(Pending {
        window,
        until_ms: now + PENDING_MS,
    });
    state.hold(vk, window);
    Decision::Trigger {
        window,
        text,
        first: true,
    }
}

/// Everything the callback keeps between events: the M4.3 trigger window
/// and swallowed presses, the M4.4 Ctrl side and timestamps. No key text.
#[derive(Debug, Default)]
pub struct CallbackState {
    pub typed: HookState,
    pub double: DoubleCtrl,
}

/// What the callback does with one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handled {
    /// The M4.3 decision ([`Decision::Pass`] while M4.3 is off).
    pub decision: Decision,
    /// The event completed a double Ctrl tap (M4.4 on).
    pub double_ctrl: bool,
}

/// The per-event work of the shared callback for the features it serves
/// (pure; the callback supplies the system). The double-Ctrl machine only
/// watches — it never changes whether the key passes.
pub fn handle(
    state: &mut CallbackState,
    event: &KeyEvent,
    features: HookFeatures,
    gate: Option<GateSnapshot>,
    epoch: u64,
    env: &dyn KeyEnv,
) -> Handled {
    let double_ctrl = match features.double_ctrl_ms {
        Some(interval) => state.double.observe(&event.stroke(), interval),
        None => {
            state.double.reset();
            false
        }
    };
    let decision = if features.typed {
        decide(&mut state.typed, event, gate, epoch, env)
    } else {
        state.typed = HookState::default();
        Decision::Pass
    };
    Handled {
        decision,
        double_ctrl,
    }
}

/// Callback timing and trigger counts (no key content).
#[derive(Debug, Default)]
pub struct HookStats {
    triggers: AtomicU64,
    double_ctrl: AtomicU64,
    slow: AtomicU64,
    max_us: AtomicU64,
}

impl HookStats {
    pub const fn new() -> Self {
        Self {
            triggers: AtomicU64::new(0),
            double_ctrl: AtomicU64::new(0),
            slow: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
        }
    }

    pub fn record(&self, micros: u64) {
        if micros > SLOW_CALLBACK_US {
            self.slow.fetch_add(1, Ordering::Relaxed);
        }
        self.max_us.fetch_max(micros, Ordering::Relaxed);
    }

    fn triggered(&self) {
        self.triggers.fetch_add(1, Ordering::Relaxed);
    }

    fn double_ctrl(&self) {
        self.double_ctrl.fetch_add(1, Ordering::Relaxed);
    }

    fn reset(&self) {
        self.triggers.store(0, Ordering::Relaxed);
        self.double_ctrl.store(0, Ordering::Relaxed);
        self.slow.store(0, Ordering::Relaxed);
        self.max_us.store(0, Ordering::Relaxed);
    }
}

static STATS: HookStats = HookStats::new();

/// Diagnostics shown in the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HookStatus {
    pub installed: bool,
    /// Features the installed hook serves right now.
    pub type_to_filter: bool,
    pub double_ctrl: bool,
    /// M4.3 popups opened by typing.
    pub triggers: u64,
    /// M4.4 double Ctrl taps recognised.
    pub double_ctrl_hits: u64,
    /// Callbacks slower than [`SLOW_CALLBACK_US`].
    pub slow_callbacks: u64,
    pub max_callback_us: u64,
}

/// Starts the hook, the IME guard and the dispatcher (abstracted for tests).
pub trait HookHost: Send + Sync {
    /// Installs the hook with its dispatcher thread; it serves nothing until
    /// [`HookHost::serve`] says so.
    fn start(&self, sink: HookSink) -> AppResult<Box<dyn Running>>;
    /// Starts the M4.3 IME/focus guard (only while M4.3 is on).
    fn start_guard(&self, target: TargetTest) -> AppResult<Box<dyn Running>>;
    /// Which features the installed callback serves.
    fn serve(&self, features: HookFeatures);
}

/// A started hook or guard; `stop` unhooks and joins its threads.
pub trait Running: Send {
    fn stop(self: Box<Self>);
}

/// The M4.3 and M4.4 switches: own the one hook while either wants it, and
/// only then; the M4.3 IME guard runs only while M4.3 is on.
pub struct KeyboardHook {
    host: Box<dyn HookHost>,
    wiring: Mutex<Option<(HookSink, TargetTest)>>,
    running: Mutex<Option<Box<dyn Running>>>,
    guard: Mutex<Option<Box<dyn Running>>>,
    served: Mutex<HookFeatures>,
}

impl KeyboardHook {
    pub fn new(host: Box<dyn HookHost>) -> Self {
        Self {
            host,
            wiring: Mutex::new(None),
            running: Mutex::new(None),
            guard: Mutex::new(None),
            served: Mutex::new(HookFeatures::default()),
        }
    }

    /// The real `WH_KEYBOARD_LL` host.
    pub fn system() -> Self {
        Self::new(Box::new(platform::SystemHost))
    }

    /// Where hook events go and which windows are M4.3 targets.
    pub fn attach(&self, sink: HookSink, target: TargetTest) {
        *lock(&self.wiring) = Some((sink, target));
    }

    /// Serves `wanted` live: installs the hook when a feature wants it,
    /// switches features on the installed hook, removes it when none does.
    /// Nothing is installed unless a feature is on. An M4.3 guard that cannot
    /// start leaves M4.3 off (and M4.4 working) and reports the error.
    pub fn apply(&self, wanted: HookFeatures) -> AppResult<()> {
        let mut running = lock(&self.running);
        let mut guard = lock(&self.guard);
        let mut served = lock(&self.served);
        if !wanted.any() {
            if running.is_some() || guard.is_some() {
                self.host.serve(HookFeatures::default());
            }
            *served = HookFeatures::default();
            if let Some(active) = guard.take() {
                active.stop();
            }
            if let Some(active) = running.take() {
                active.stop();
                tracing::info!("keyboard hook removed");
            }
            return Ok(());
        }
        let (sink, target) = lock(&self.wiring)
            .clone()
            .ok_or_else(|| AppError::State("keyboard hook is not attached".into()))?;
        if running.is_none() {
            // A new hook serves nothing until `serve` below.
            *running = Some(self.host.start(sink)?);
            STATS.reset();
            tracing::info!("keyboard hook installed");
        }
        let mut serving = wanted;
        let mut outcome = Ok(());
        if wanted.typed && guard.is_none() {
            match self.host.start_guard(target) {
                Ok(started) => *guard = Some(started),
                Err(error) => {
                    serving.typed = false;
                    outcome = Err(error);
                }
            }
        }
        // Switched off first, then its guard stopped; the guard is started
        // before M4.3 is served.
        self.host.serve(serving);
        *served = serving;
        if !serving.typed {
            if let Some(active) = guard.take() {
                active.stop();
            }
        }
        if !serving.any() {
            if let Some(active) = running.take() {
                active.stop();
                tracing::info!("keyboard hook removed");
            }
        }
        outcome
    }

    pub fn is_installed(&self) -> bool {
        lock(&self.running).is_some()
    }

    /// The M4.3 IME guard thread is running.
    pub fn is_guarding(&self) -> bool {
        lock(&self.guard).is_some()
    }

    pub fn status(&self) -> HookStatus {
        let installed = self.is_installed();
        let served = *lock(&self.served);
        HookStatus {
            installed,
            type_to_filter: installed && served.typed,
            double_ctrl: installed && served.double_ctrl_ms.is_some(),
            triggers: STATS.triggers.load(Ordering::Relaxed),
            double_ctrl_hits: STATS.double_ctrl.load(Ordering::Relaxed),
            slow_callbacks: STATS.slow.load(Ordering::Relaxed),
            max_callback_us: STATS.max_us.load(Ordering::Relaxed),
        }
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        let _ = self.apply(HookFeatures::default());
    }
}

/// Types `text` back into `window` (fail-open for a popup that could not
/// open); only while `window` is still in front. Tagged with
/// [`OWN_INPUT_MARK`] so the hook lets it through.
pub fn replay(window: isize, text: &str) -> bool {
    platform::replay(window, text)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Serialises tests that use the process-wide hook and gate.
#[cfg(test)]
pub static TEST_SERIAL: Mutex<()> = Mutex::new(());

#[cfg(windows)]
mod platform {
    use super::{
        handle, CallbackState, Decision, HookEvent, HookFeatures, HookHost, HookSink, KeyEnv,
        KeyEvent, KeyText, Modifiers, Running, TypedKey, OWN_INPUT_MARK, STATS,
    };
    use crate::error::{AppError, AppResult};
    use crate::ime_guard::{self, FocusState, GuardThread, TargetTest, GATE};
    use crate::win_context::win32;
    use std::cell::RefCell;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Instant;
    use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyState, GetKeyboardLayout, SendInput, ToUnicodeEx, INPUT, INPUT_0,
        INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        VIRTUAL_KEY, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW,
        GetWindowThreadProcessId, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
        PM_NOREMOVE, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
        WM_USER,
    };

    /// Posted by the callback to the dispatcher thread.
    const WM_TYPED_FIRST: u32 = WM_APP + 0x41;
    const WM_TYPED_MORE: u32 = WM_APP + 0x42;
    const WM_DOUBLE_CTRL: u32 = WM_APP + 0x43;
    /// `ToUnicodeEx` flag: do not change the keyboard (dead-key) state.
    const TO_UNICODE_NO_STATE_CHANGE: u32 = 0x4;

    /// Only one system hook at a time (the callback state is process-wide).
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static DISPATCH_THREAD: AtomicU32 = AtomicU32::new(0);
    /// Features the callback serves: M4.3 on/off, M4.4 interval (0: off).
    static SERVE_TYPED: AtomicBool = AtomicBool::new(false);
    static SERVE_DOUBLE_MS: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        // The callback runs on the hook thread only.
        static STATE: RefCell<CallbackState> = RefCell::new(CallbackState::default());
    }

    fn served() -> HookFeatures {
        let interval = SERVE_DOUBLE_MS.load(Ordering::Relaxed);
        HookFeatures {
            typed: SERVE_TYPED.load(Ordering::Relaxed),
            double_ctrl_ms: (interval != 0).then_some(interval),
        }
    }

    fn pressed(vk: VIRTUAL_KEY) -> bool {
        // SAFETY: no preconditions.
        let state = unsafe { GetAsyncKeyState(i32::from(vk.0)) };
        state < 0
    }

    pub struct SystemEnv;

    impl KeyEnv for SystemEnv {
        fn foreground(&self) -> isize {
            // SAFETY: no preconditions.
            win32::raw(unsafe { GetForegroundWindow() })
        }

        fn focus(&self, window: isize) -> Option<FocusState> {
            ime_guard::focus_state(window)
        }

        fn modifiers(&self) -> Modifiers {
            Modifiers {
                ctrl: pressed(VK_CONTROL),
                alt: pressed(VK_MENU),
                win: pressed(VK_LWIN) || pressed(VK_RWIN),
            }
        }

        fn text(&self, window: isize, vk: u32, scan: u32) -> Option<KeyText> {
            let thread = if window != 0 {
                // SAFETY: tolerates stale handles (returns 0).
                unsafe { GetWindowThreadProcessId(win32::hwnd(window), None) }
            } else {
                0
            };
            // SAFETY: no preconditions; thread 0 is the calling thread.
            let layout = unsafe { GetKeyboardLayout(thread) };
            let mut keys = [0u8; 256];
            if pressed(VK_SHIFT) {
                keys[usize::from(VK_SHIFT.0)] = 0x80;
            }
            // SAFETY: no preconditions. Best effort: only the letter case
            // depends on it, and filtering ignores case.
            if unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) } & 1 != 0 {
                keys[usize::from(VK_CAPITAL.0)] = 0x01;
            }
            let mut buffer = [0u16; 4];
            // SAFETY: buffers outlive the call; flag 0x4 leaves the kernel
            // keyboard state (dead keys) untouched (Windows 10 1607+).
            let count = unsafe {
                ToUnicodeEx(
                    vk,
                    scan,
                    &keys,
                    &mut buffer,
                    TO_UNICODE_NO_STATE_CHANGE,
                    Some(layout),
                )
            };
            let count = usize::try_from(count).ok().filter(|count| *count > 0)?;
            KeyText::from_units(buffer.get(..count)?)
        }

        fn now_ms(&self) -> u64 {
            ime_guard::now_ms()
        }
    }

    fn post(window: isize, text: KeyText, first: bool) -> bool {
        let thread = DISPATCH_THREAD.load(Ordering::SeqCst);
        if thread == 0 {
            return false;
        }
        let message = if first { WM_TYPED_FIRST } else { WM_TYPED_MORE };
        // SAFETY: posting plain integers; the dispatcher decodes them.
        unsafe {
            PostThreadMessageW(
                thread,
                message,
                WPARAM(text.packed() as usize),
                LPARAM(window),
            )
        }
        .is_ok()
    }

    /// Posts a bare "double Ctrl" (only the window in front, no key).
    fn post_double_ctrl(window: isize) -> bool {
        let thread = DISPATCH_THREAD.load(Ordering::SeqCst);
        if thread == 0 {
            return false;
        }
        // SAFETY: posting plain integers; the dispatcher decodes them.
        unsafe { PostThreadMessageW(thread, WM_DOUBLE_CTRL, WPARAM(0), LPARAM(window)) }.is_ok()
    }

    /// The per-event work of the callback; `true` swallows the event.
    fn on_key(wparam: WPARAM, lparam: LPARAM) -> bool {
        if lparam.0 == 0 {
            return false;
        }
        // SAFETY: for HC_ACTION, lparam points at a KBDLLHOOKSTRUCT that is
        // valid for the duration of the call.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        let event = KeyEvent {
            vk: info.vkCode,
            scan: info.scanCode,
            down: message == WM_KEYDOWN || message == WM_SYSKEYDOWN,
            system: message == WM_SYSKEYDOWN || message == WM_SYSKEYUP,
            extra: info.dwExtraInfo,
            injected: (info.flags & LLKHF_INJECTED).0 != 0,
            time_ms: info.time,
        };
        let features = served();
        STATE.with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return false;
            };
            // The gate is only read for M4.3 (its guard runs only then).
            let (gate, epoch) = if features.typed {
                (GATE.read(), GATE.epoch())
            } else {
                (None, 0)
            };
            let handled = handle(&mut state, &event, features, gate, epoch, &SystemEnv);
            if handled.double_ctrl && post_double_ctrl(SystemEnv.foreground()) {
                STATS.double_ctrl();
            }
            match handled.decision {
                Decision::Pass => false,
                Decision::PassAndRefresh => {
                    GATE.invalidate();
                    ime_guard::request_refresh();
                    false
                }
                Decision::Swallow => true,
                Decision::Trigger {
                    window,
                    text,
                    first,
                } => {
                    if post(window, text, first) {
                        if first {
                            STATS.triggered();
                        }
                        true
                    } else {
                        state.typed.cancel(event.vk);
                        false
                    }
                }
            }
        })
    }

    /// The `WH_KEYBOARD_LL` callback.
    pub unsafe extern "system" fn keyboard_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code == HC_ACTION as i32 && ACTIVE.load(Ordering::Relaxed) {
            let started = Instant::now();
            // Fail-open: a panic passes the key on.
            let swallow =
                catch_unwind(AssertUnwindSafe(|| on_key(wparam, lparam))).unwrap_or(false);
            STATS.record(started.elapsed().as_micros() as u64);
            if swallow {
                return LRESULT(1);
            }
        }
        // SAFETY: forwarding the event unchanged, as the hook chain requires.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    fn create_queue() {
        let mut message = MSG::default();
        // SAFETY: creates this thread's message queue before its id is published.
        unsafe {
            let _ = PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE);
        }
    }

    fn quit(thread_id: u32, join: std::thread::JoinHandle<()>) {
        // SAFETY: posting WM_QUIT to a thread we own; failure means it is gone.
        let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        // Stopped from that very thread (the last owner went away inside a
        // callback): it ends on its own after WM_QUIT; joining would hang.
        if join.thread().id() != std::thread::current().id() {
            let _ = join.join();
        }
    }

    fn spawn_loop(
        name: &str,
        body: impl FnOnce(std::sync::mpsc::Sender<Result<u32, String>>) + Send + 'static,
    ) -> AppResult<(u32, std::thread::JoinHandle<()>)> {
        let (ready_sender, ready_receiver) = std::sync::mpsc::channel::<Result<u32, String>>();
        let join = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || body(ready_sender))?;
        match ready_receiver.recv() {
            Ok(Ok(thread_id)) => Ok((thread_id, join)),
            Ok(Err(message)) => {
                let _ = join.join();
                Err(AppError::State(message))
            }
            Err(_) => Err(AppError::State(format!("{name} exited early"))),
        }
    }

    /// Turns posted messages back into [`HookEvent`]s for the sink, in order.
    fn dispatch_loop(sink: HookSink, ready: std::sync::mpsc::Sender<Result<u32, String>>) {
        create_queue();
        // SAFETY: no preconditions.
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        let mut message = MSG::default();
        // SAFETY: standard blocking message loop; exits on WM_QUIT or error.
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
            let window = message.lParam.0;
            let event = match message.message {
                WM_DOUBLE_CTRL => HookEvent::DoubleCtrl { window },
                WM_TYPED_FIRST | WM_TYPED_MORE => {
                    let Some(text) = KeyText::unpack(message.wParam.0 as u32) else {
                        continue;
                    };
                    HookEvent::Typed(TypedKey {
                        window,
                        text: text.text(),
                        first: message.message == WM_TYPED_FIRST,
                    })
                }
                _ => continue,
            };
            if catch_unwind(AssertUnwindSafe(|| sink(event))).is_err() {
                tracing::warn!("keyboard hook sink panicked");
            }
        }
    }

    fn hook_loop(ready: std::sync::mpsc::Sender<Result<u32, String>>) {
        create_queue();
        // SAFETY: the module handle of our own executable.
        let module = unsafe { GetModuleHandleW(None) }
            .ok()
            .map(|module| HINSTANCE(module.0));
        // SAFETY: a low-level hook needs no DLL: the callback runs on this
        // thread, in this process, while it waits in GetMessageW below.
        let hook =
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) } {
                Ok(hook) => hook,
                Err(error) => {
                    let _ = ready.send(Err(format!("keyboard hook refused: {error}")));
                    return;
                }
            };
        ACTIVE.store(true, Ordering::SeqCst);
        // SAFETY: no preconditions.
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        let mut message = MSG::default();
        // SAFETY: the loop only pumps; the callback runs inside GetMessageW.
        unsafe {
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        ACTIVE.store(false, Ordering::SeqCst);
        // SAFETY: removing the hook this thread installed.
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        STATE.with(|state| *state.borrow_mut() = CallbackState::default());
    }

    struct SystemRunning {
        hook: (u32, std::thread::JoinHandle<()>),
        dispatcher: (u32, std::thread::JoinHandle<()>),
    }

    impl Running for SystemRunning {
        fn stop(self: Box<Self>) {
            let this = *self;
            // Unhook first: from here on every key goes straight through.
            quit(this.hook.0, this.hook.1);
            SERVE_TYPED.store(false, Ordering::SeqCst);
            SERVE_DOUBLE_MS.store(0, Ordering::SeqCst);
            DISPATCH_THREAD.store(0, Ordering::SeqCst);
            quit(this.dispatcher.0, this.dispatcher.1);
            INSTALLED.store(false, Ordering::SeqCst);
        }
    }

    struct GuardRunning(GuardThread);

    impl Running for GuardRunning {
        fn stop(self: Box<Self>) {
            self.0.stop();
        }
    }

    pub struct SystemHost;

    impl HookHost for SystemHost {
        fn start(&self, sink: HookSink) -> AppResult<Box<dyn Running>> {
            if INSTALLED.swap(true, Ordering::SeqCst) {
                return Err(AppError::State(
                    "a keyboard hook is already installed".into(),
                ));
            }
            // A new hook serves nothing until it is told to.
            self.serve(HookFeatures::default());
            let started = (|| {
                let dispatcher = spawn_loop("listrun-hook-dispatch", move |ready| {
                    dispatch_loop(sink, ready)
                })?;
                DISPATCH_THREAD.store(dispatcher.0, Ordering::SeqCst);
                match spawn_loop("listrun-keyboard-hook", hook_loop) {
                    Ok(hook) => Ok(SystemRunning { hook, dispatcher }),
                    Err(error) => {
                        DISPATCH_THREAD.store(0, Ordering::SeqCst);
                        quit(dispatcher.0, dispatcher.1);
                        Err(error)
                    }
                }
            })();
            match started {
                Ok(running) => Ok(Box::new(running)),
                Err(error) => {
                    INSTALLED.store(false, Ordering::SeqCst);
                    Err(error)
                }
            }
        }

        fn start_guard(&self, target: TargetTest) -> AppResult<Box<dyn Running>> {
            GuardThread::spawn(target)
                .map(|guard| Box::new(GuardRunning(guard)) as Box<dyn Running>)
        }

        fn serve(&self, features: HookFeatures) {
            SERVE_TYPED.store(features.typed, Ordering::SeqCst);
            SERVE_DOUBLE_MS.store(features.double_ctrl_ms.unwrap_or(0), Ordering::SeqCst);
        }
    }

    fn key_input(vk: u16, unit: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: OWN_INPUT_MARK,
                },
            },
        }
    }

    pub fn replay(window: isize, text: &str) -> bool {
        // SAFETY: no preconditions.
        if text.is_empty() || win32::raw(unsafe { GetForegroundWindow() }) != window {
            return false;
        }
        let mut inputs = Vec::new();
        for character in text.chars() {
            if character == super::BACKSPACE {
                inputs.push(key_input(VK_BACK.0, 0, KEYBD_EVENT_FLAGS(0)));
                inputs.push(key_input(VK_BACK.0, 0, KEYEVENTF_KEYUP));
                continue;
            }
            let mut units = [0u16; 2];
            for unit in character.encode_utf16(&mut units) {
                inputs.push(key_input(0, *unit, KEYEVENTF_UNICODE));
                inputs.push(key_input(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
        }
        // SAFETY: `inputs` is a valid slice of keyboard INPUTs.
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        sent as usize == inputs.len()
    }

    #[cfg(test)]
    pub fn post_for_test(window: isize, text: KeyText, first: bool) -> bool {
        post(window, text, first)
    }

    #[cfg(test)]
    pub fn served_for_test() -> HookFeatures {
        served()
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{HookFeatures, HookHost, HookSink, Running};
    use crate::error::{AppError, AppResult};
    use crate::ime_guard::TargetTest;

    pub struct SystemHost;

    impl HookHost for SystemHost {
        fn start(&self, _sink: HookSink) -> AppResult<Box<dyn Running>> {
            Err(AppError::State("the keyboard hook needs Windows".into()))
        }

        fn start_guard(&self, _target: TargetTest) -> AppResult<Box<dyn Running>> {
            Err(AppError::State("the IME guard needs Windows".into()))
        }

        fn serve(&self, _features: HookFeatures) {}
    }

    pub fn replay(_window: isize, _text: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime_guard::GATE_TTL_MS;
    use std::cell::Cell;

    const EXPLORER: isize = 0x100;
    const LIST: isize = 0x101;
    const POPUP: isize = 0x900;
    const KEY_A: u32 = 0x41;
    const KEY_B: u32 = 0x42;
    const KEY_1: u32 = 0x31;
    const VK_SHIFT: u32 = 0x10;
    const VK_F1: u32 = 0x70;
    const VK_RETURN: u32 = 0x0D;

    /// Scripted system: a US layout for letters, digits and space.
    struct Env {
        foreground: Cell<isize>,
        focus: Cell<FocusState>,
        modifiers: Cell<Modifiers>,
        shift: Cell<bool>,
        now: Cell<u64>,
    }

    impl Default for Env {
        fn default() -> Self {
            Self {
                foreground: Cell::new(EXPLORER),
                focus: Cell::new(FocusState {
                    focus: LIST,
                    caret: false,
                    menu: false,
                }),
                modifiers: Cell::new(Modifiers::default()),
                shift: Cell::new(false),
                now: Cell::new(10_000),
            }
        }
    }

    impl KeyEnv for Env {
        fn foreground(&self) -> isize {
            self.foreground.get()
        }
        fn focus(&self, _window: isize) -> Option<FocusState> {
            Some(self.focus.get())
        }
        fn modifiers(&self) -> Modifiers {
            self.modifiers.get()
        }
        fn text(&self, _window: isize, vk: u32, _scan: u32) -> Option<KeyText> {
            let character = match vk {
                0x41..=0x5A if self.shift.get() => char::from(vk as u8),
                0x41..=0x5A => char::from(vk as u8).to_ascii_lowercase(),
                0x31 if self.shift.get() => '!',
                0x30..=0x39 | 0x20 => char::from(vk as u8),
                0x0D => '\r',
                _ => return None,
            };
            KeyText::from_units(&[character as u16])
        }
        fn now_ms(&self) -> u64 {
            self.now.get()
        }
    }

    fn gate(env: &Env) -> GateSnapshot {
        GateSnapshot {
            window: EXPLORER,
            focus: LIST,
            allowed: true,
            epoch: 3,
            at_ms: env.now.get(),
        }
    }

    fn down(vk: u32) -> KeyEvent {
        KeyEvent {
            vk,
            scan: 0,
            down: true,
            system: false,
            extra: 0,
            injected: false,
            time_ms: 0,
        }
    }

    fn up(vk: u32) -> KeyEvent {
        KeyEvent {
            down: false,
            ..down(vk)
        }
    }

    fn typed(decision: Decision) -> Option<(String, bool)> {
        match decision {
            Decision::Trigger { text, first, .. } => Some((text.text(), first)),
            _ => None,
        }
    }

    #[test]
    fn first_printable_key_triggers_and_early_keys_follow_it() {
        let env = Env::default();
        let mut state = HookState::default();
        let gate = Some(gate(&env));
        let first = decide(&mut state, &down(KEY_A), gate, 3, &env);
        assert_eq!(
            first,
            Decision::Trigger {
                window: EXPLORER,
                text: KeyText::from_units(&[u16::from(b'a')]).unwrap(),
                first: true
            }
        );
        // Its release is swallowed too: nothing of it reaches Explorer.
        assert_eq!(
            decide(&mut state, &up(KEY_A), gate, 3, &env),
            Decision::Swallow
        );
        // Keys typed before the popup has the focus join the seed — even
        // space and backspace, and without asking the gate again.
        env.now.set(env.now.get() + 150);
        assert_eq!(
            typed(decide(&mut state, &down(VK_SPACE), None, 99, &env)),
            Some((" ".into(), false))
        );
        assert_eq!(
            typed(decide(&mut state, &down(VK_BACK), None, 99, &env)),
            Some(("\u{8}".into(), false))
        );
        env.now.set(env.now.get() + PENDING_MS);
        assert_eq!(
            typed(decide(&mut state, &down(KEY_B), None, 99, &env)),
            Some(("b".into(), false))
        );
        // Enter is not text: it goes through.
        assert_eq!(
            decide(&mut state, &down(VK_RETURN), None, 99, &env),
            Decision::Pass
        );
        // The popup took the focus: keys go to it, not through the hook.
        env.foreground.set(POPUP);
        assert_eq!(
            decide(&mut state, &up(KEY_B), None, 99, &env),
            Decision::Pass
        );
        assert_eq!(
            decide(&mut state, &down(KEY_B), None, 99, &env),
            Decision::Pass
        );
        // Back in Explorer, the next key is a new trigger only with a fresh gate.
        env.foreground.set(EXPLORER);
        assert_eq!(
            decide(&mut state, &down(KEY_B), None, 3, &env),
            Decision::Pass
        );
        assert_eq!(
            typed(decide(
                &mut state,
                &down(KEY_B),
                Some(self::gate(&env)),
                3,
                &env
            )),
            Some(("b".into(), true))
        );
    }

    #[test]
    fn the_follow_up_window_closes_after_a_pause() {
        let env = Env::default();
        let mut state = HookState::default();
        let snapshot = gate(&env);
        assert!(typed(decide(&mut state, &down(KEY_A), Some(snapshot), 3, &env)).is_some());
        env.now.set(env.now.get() + PENDING_MS + 1);
        // Pending is over and the gate is now stale by age.
        const { assert!(GATE_TTL_MS > PENDING_MS) };
        assert_eq!(
            typed(decide(&mut state, &down(KEY_B), Some(snapshot), 3, &env)),
            Some(("b".into(), true))
        );
        env.now.set(env.now.get() + GATE_TTL_MS + 1);
        assert_eq!(
            decide(&mut state, &down(KEY_A), Some(snapshot), 3, &env),
            Decision::Pass
        );
    }

    #[test]
    fn anything_doubtful_lets_the_key_through() {
        let env = Env::default();
        let fresh = gate(&env);
        let pass = |gate: Option<GateSnapshot>, epoch: u64, event: KeyEvent, env: &Env| {
            decide(&mut HookState::default(), &event, gate, epoch, env) == Decision::Pass
        };
        assert!(pass(None, 3, down(KEY_A), &env));
        assert!(pass(Some(fresh), 4, down(KEY_A), &env), "stale epoch");
        assert!(pass(
            Some(GateSnapshot {
                allowed: false,
                ..fresh
            }),
            3,
            down(KEY_A),
            &env
        ));
        assert!(pass(
            Some(GateSnapshot {
                window: 0x200,
                ..fresh
            }),
            3,
            down(KEY_A),
            &env
        ));
        // Our own replayed input, IME-processed and injected-unicode keys.
        assert!(pass(
            Some(fresh),
            3,
            KeyEvent {
                extra: OWN_INPUT_MARK,
                ..down(KEY_A)
            },
            &env
        ));
        assert!(pass(Some(fresh), 3, down(VK_PROCESSKEY), &env));
        assert!(pass(Some(fresh), 3, down(VK_PACKET), &env));
        // Space, function keys, Enter and dead keys never start a query.
        assert!(pass(Some(fresh), 3, down(VK_SPACE), &env));
        assert!(pass(Some(fresh), 3, down(VK_F1), &env));
        assert!(pass(Some(fresh), 3, down(VK_RETURN), &env));
        assert!(pass(Some(fresh), 3, down(0xBA), &env), "dead key");
        assert!(pass(
            Some(fresh),
            3,
            KeyEvent {
                system: true,
                ..down(KEY_A)
            },
            &env
        ));
        for modifiers in [
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
            Modifiers {
                alt: true,
                ..Default::default()
            },
            Modifiers {
                win: true,
                ..Default::default()
            },
        ] {
            env.modifiers.set(modifiers);
            assert!(pass(Some(fresh), 3, down(KEY_A), &env), "{modifiers:?}");
        }
        env.modifiers.set(Modifiers::default());
        // Focus moved to another control, a caret appeared, a menu opened.
        for focus in [
            FocusState {
                focus: 0x102,
                caret: false,
                menu: false,
            },
            FocusState {
                focus: LIST,
                caret: true,
                menu: false,
            },
            FocusState {
                focus: LIST,
                caret: false,
                menu: true,
            },
        ] {
            env.focus.set(focus);
            assert!(pass(Some(fresh), 3, down(KEY_A), &env), "{focus:?}");
        }
        env.focus.set(Env::default().focus.get());
        env.foreground.set(0);
        assert!(pass(Some(fresh), 3, down(KEY_A), &env));
    }

    #[test]
    fn shifted_keys_seed_their_character_and_modifier_releases_refresh() {
        let env = Env::default();
        let mut state = HookState::default();
        let fresh = Some(gate(&env));
        assert_eq!(
            decide(&mut state, &down(VK_SHIFT), fresh, 3, &env),
            Decision::Pass
        );
        env.shift.set(true);
        assert_eq!(
            typed(decide(
                &mut HookState::default(),
                &down(KEY_1),
                fresh,
                3,
                &env
            )),
            Some(("!".into(), true))
        );
        assert_eq!(
            typed(decide(&mut state, &down(KEY_A), fresh, 3, &env)),
            Some(("A".into(), true))
        );
        assert_eq!(
            decide(&mut state, &up(VK_SHIFT), None, 3, &env),
            Decision::PassAndRefresh
        );
        // IME toggles (Kanji/Hangul) are never triggers either.
        assert_eq!(
            decide(&mut HookState::default(), &down(0x19), fresh, 3, &env),
            Decision::Pass
        );
        assert_eq!(
            decide(&mut HookState::default(), &up(0x19), fresh, 3, &env),
            Decision::PassAndRefresh
        );
        // A trigger that could not be posted is forgotten (fail-open).
        state.cancel(KEY_A);
        assert_eq!(
            decide(&mut state, &up(KEY_A), None, 3, &env),
            Decision::Pass
        );
        assert_eq!(
            decide(&mut state, &down(KEY_B), None, 3, &env),
            Decision::Pass
        );
    }

    #[test]
    fn key_text_packs_into_a_message_parameter() {
        let letter = KeyText::from_units(&[u16::from(b'x')]).unwrap();
        assert_eq!(KeyText::unpack(letter.packed()), Some(letter));
        let mut units = [0u16; 2];
        let emoji: Vec<u16> = '😀'.encode_utf16(&mut units).to_vec();
        let pair = KeyText::from_units(&emoji).unwrap();
        assert_eq!(KeyText::unpack(pair.packed()).unwrap().text(), "😀");
        assert!(pair.is_printable(false));
        assert!(KeyText::from_units(&['中' as u16])
            .unwrap()
            .is_printable(false));
        assert!(!KeyText::from_units(&[u16::from(b' ')])
            .unwrap()
            .is_printable(false));
        assert!(KeyText::from_units(&[u16::from(b' ')])
            .unwrap()
            .is_printable(true));
        assert!(!KeyText::from_units(&[0x0D]).unwrap().is_printable(true));
        assert!(!KeyText::backspace().is_printable(true));
        assert_eq!(KeyText::from_units(&[]), None);
        assert_eq!(KeyText::from_units(&[0]), None);
        assert_eq!(KeyText::from_units(&[1, 2, 3]), None);
        assert_eq!(KeyText::unpack(0), None);
    }

    #[test]
    fn candidate_and_gate_keys_do_not_overlap() {
        for vk in 0..=0xFFu32 {
            assert!(!(is_gate_key(vk) && is_first_key_candidate(vk)), "{vk:#x}");
        }
        assert!(is_first_key_candidate(KEY_A) && is_first_key_candidate(0x60));
        assert!(!is_first_key_candidate(VK_SPACE) && !is_first_key_candidate(0x6C));
    }

    const VK_LCONTROL: u32 = 0xA2;
    const VK_RCONTROL: u32 = 0xA3;

    fn at(event: KeyEvent, time_ms: u32) -> KeyEvent {
        KeyEvent { time_ms, ..event }
    }

    const BOTH: HookFeatures = HookFeatures {
        typed: true,
        double_ctrl_ms: Some(300),
    };
    const DOUBLE_ONLY: HookFeatures = HookFeatures {
        typed: false,
        double_ctrl_ms: Some(300),
    };
    const TYPED_ONLY: HookFeatures = HookFeatures {
        typed: true,
        double_ctrl_ms: None,
    };

    #[test]
    fn the_shared_callback_serves_each_feature_only_while_it_is_on() {
        let env = Env::default();
        let fresh = Some(gate(&env));
        let script = [
            at(down(VK_LCONTROL), 1_000),
            at(up(VK_LCONTROL), 1_060),
            at(down(VK_LCONTROL), 1_200),
            at(up(VK_LCONTROL), 1_260),
        ];
        // M4.4 only: the Ctrl taps hit, nothing is swallowed, and a letter
        // that M4.3 would take passes untouched.
        let mut state = CallbackState::default();
        let outcomes: Vec<Handled> = script
            .iter()
            .map(|event| handle(&mut state, event, DOUBLE_ONLY, fresh, 3, &env))
            .collect();
        assert!(outcomes
            .iter()
            .all(|handled| handled.decision == Decision::Pass));
        assert_eq!(
            outcomes
                .iter()
                .map(|handled| handled.double_ctrl)
                .collect::<Vec<_>>(),
            vec![false, false, false, true]
        );
        assert_eq!(
            handle(&mut state, &down(KEY_A), DOUBLE_ONLY, fresh, 3, &env),
            Handled {
                decision: Decision::Pass,
                double_ctrl: false
            }
        );

        // Both on: the same taps still hit (Ctrl is never an M4.3 trigger)
        // and M4.3 still takes the first letter, which also resets M4.4.
        let mut state = CallbackState::default();
        let hits = script
            .iter()
            .filter(|event| handle(&mut state, event, BOTH, fresh, 3, &env).double_ctrl)
            .count();
        assert_eq!(hits, 1);
        let letter = handle(&mut state, &at(down(KEY_A), 1_300), BOTH, fresh, 3, &env);
        assert_eq!(typed(letter.decision), Some(("a".into(), true)));
        let mut state = CallbackState::default();
        handle(&mut state, &script[0], BOTH, fresh, 3, &env);
        handle(&mut state, &script[1], BOTH, fresh, 3, &env);
        handle(&mut state, &at(down(KEY_A), 1_100), BOTH, fresh, 3, &env);
        assert!(!handle(&mut state, &script[2], BOTH, fresh, 3, &env).double_ctrl);
        assert!(!handle(&mut state, &script[3], BOTH, fresh, 3, &env).double_ctrl);

        // M4.3 only: taps never hit; switched off, M4.4 forgets a half tap.
        let mut state = CallbackState::default();
        assert!(!script
            .iter()
            .any(|event| handle(&mut state, event, TYPED_ONLY, fresh, 3, &env).double_ctrl));
        let mut state = CallbackState::default();
        handle(&mut state, &script[0], DOUBLE_ONLY, fresh, 3, &env);
        handle(&mut state, &script[1], DOUBLE_ONLY, fresh, 3, &env);
        handle(&mut state, &down(KEY_B), TYPED_ONLY, None, 3, &env);
        assert!(state.double.is_idle());
        // M4.3 switched off forgets its pending burst: the next key passes.
        let mut state = CallbackState::default();
        assert!(typed(handle(&mut state, &down(KEY_A), BOTH, fresh, 3, &env).decision).is_some());
        handle(&mut state, &up(VK_RCONTROL), DOUBLE_ONLY, None, 3, &env);
        assert_eq!(
            handle(&mut state, &down(KEY_B), BOTH, None, 3, &env).decision,
            Decision::Pass
        );
    }

    /// Records what the manager asks of the host.
    #[derive(Default)]
    struct FakeHost {
        starts: AtomicU64,
        stops: Arc<AtomicU64>,
        guard_starts: AtomicU64,
        guard_stops: Arc<AtomicU64>,
        served: Mutex<Vec<HookFeatures>>,
        fail: bool,
        fail_guard: bool,
    }

    struct FakeRunning(Arc<AtomicU64>);

    impl Running for FakeRunning {
        fn stop(self: Box<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl HookHost for Arc<FakeHost> {
        fn start(&self, _sink: HookSink) -> AppResult<Box<dyn Running>> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(AppError::State("refused".into()));
            }
            Ok(Box::new(FakeRunning(Arc::clone(&self.stops))))
        }

        fn start_guard(&self, _target: TargetTest) -> AppResult<Box<dyn Running>> {
            self.guard_starts.fetch_add(1, Ordering::SeqCst);
            if self.fail_guard {
                return Err(AppError::State("no guard".into()));
            }
            Ok(Box::new(FakeRunning(Arc::clone(&self.guard_stops))))
        }

        fn serve(&self, features: HookFeatures) {
            lock(&self.served).push(features);
        }
    }

    impl FakeHost {
        fn counts(&self) -> [u64; 4] {
            [
                self.starts.load(Ordering::SeqCst),
                self.stops.load(Ordering::SeqCst),
                self.guard_starts.load(Ordering::SeqCst),
                self.guard_stops.load(Ordering::SeqCst),
            ]
        }

        fn last_served(&self) -> Option<HookFeatures> {
            lock(&self.served).last().copied()
        }
    }

    fn wiring() -> (HookSink, TargetTest) {
        (Arc::new(|_| {}), Arc::new(|_| true))
    }

    #[test]
    fn the_hook_exists_only_while_a_switch_wants_it() {
        let host = Arc::new(FakeHost::default());
        let hook = KeyboardHook::new(Box::new(Arc::clone(&host)));
        // Default settings never ask for it.
        hook.apply(HookFeatures::default()).unwrap();
        assert!(hook.apply(TYPED_ONLY).is_err(), "not attached yet");
        assert_eq!(host.counts(), [0, 0, 0, 0]);
        let (sink, target) = wiring();
        hook.attach(sink, target);
        hook.apply(HookFeatures::default()).unwrap();
        assert_eq!(host.counts(), [0, 0, 0, 0]);
        hook.apply(TYPED_ONLY).unwrap();
        hook.apply(TYPED_ONLY).unwrap();
        assert_eq!(host.counts(), [1, 0, 1, 0]);
        assert!(hook.status().installed && hook.status().type_to_filter);
        hook.apply(HookFeatures::default()).unwrap();
        assert!(!hook.is_installed() && !hook.is_guarding());
        assert_eq!(host.counts(), [1, 1, 1, 1]);
        assert_eq!(host.last_served(), Some(HookFeatures::default()));
        hook.apply(TYPED_ONLY).unwrap();
        drop(hook);
        assert_eq!(host.counts(), [2, 2, 2, 2], "dropping unhooks");

        let failing = Arc::new(FakeHost {
            fail: true,
            ..Default::default()
        });
        let hook = KeyboardHook::new(Box::new(Arc::clone(&failing)));
        let (sink, target) = wiring();
        hook.attach(sink, target);
        assert!(hook.apply(BOTH).is_err());
        assert!(!hook.is_installed());
        assert_eq!(failing.counts(), [1, 0, 0, 0]);
    }

    #[test]
    fn both_features_share_one_hook_and_switch_independently() {
        let host = Arc::new(FakeHost::default());
        let hook = KeyboardHook::new(Box::new(Arc::clone(&host)));
        let (sink, target) = wiring();
        hook.attach(sink, target);
        // M4.4 alone: the hook, no IME guard.
        hook.apply(DOUBLE_ONLY).unwrap();
        assert_eq!(host.counts(), [1, 0, 0, 0]);
        assert_eq!(host.last_served(), Some(DOUBLE_ONLY));
        let status = hook.status();
        assert!(status.installed && status.double_ctrl && !status.type_to_filter);
        // M4.3 joins: same hook, its guard starts before it is served.
        hook.apply(BOTH).unwrap();
        assert_eq!(host.counts(), [1, 0, 1, 0]);
        assert_eq!(host.last_served(), Some(BOTH));
        assert!(hook.is_guarding());
        // A new interval is served live, nothing restarts.
        let slower = HookFeatures {
            double_ctrl_ms: Some(500),
            ..BOTH
        };
        hook.apply(slower).unwrap();
        assert_eq!(host.counts(), [1, 0, 1, 0]);
        assert_eq!(host.last_served(), Some(slower));
        // M4.4 leaves: M4.3 keeps the same hook.
        hook.apply(TYPED_ONLY).unwrap();
        assert_eq!(host.counts(), [1, 0, 1, 0]);
        assert!(hook.status().type_to_filter && !hook.status().double_ctrl);
        // Back to M4.4 alone: M4.3 is switched off, then its guard stops.
        hook.apply(DOUBLE_ONLY).unwrap();
        assert_eq!(host.counts(), [1, 0, 1, 1]);
        assert_eq!(host.last_served(), Some(DOUBLE_ONLY));
        assert!(hook.is_installed() && !hook.is_guarding());
        // Both off: zero hooks.
        hook.apply(HookFeatures::default()).unwrap();
        assert_eq!(host.counts(), [1, 1, 1, 1]);
        assert!(!hook.status().installed);
        assert!(!hook.status().double_ctrl);
    }

    #[test]
    fn a_guard_that_cannot_start_keeps_the_other_feature_alive() {
        let host = Arc::new(FakeHost {
            fail_guard: true,
            ..Default::default()
        });
        let hook = KeyboardHook::new(Box::new(Arc::clone(&host)));
        let (sink, target) = wiring();
        hook.attach(sink, target);
        assert!(hook.apply(BOTH).is_err());
        assert!(hook.is_installed(), "M4.4 still served");
        assert_eq!(host.last_served(), Some(DOUBLE_ONLY));
        // M4.3 alone with no guard: nothing to serve, the hook goes.
        assert!(hook.apply(TYPED_ONLY).is_err());
        assert!(!hook.is_installed());
        assert_eq!(host.counts(), [1, 1, 2, 0]);
    }

    #[test]
    fn slow_callbacks_are_counted() {
        let stats = HookStats::new();
        stats.record(40);
        stats.record(SLOW_CALLBACK_US + 1);
        stats.record(200);
        assert_eq!(stats.slow.load(Ordering::Relaxed), 1);
        assert_eq!(stats.max_us.load(Ordering::Relaxed), SLOW_CALLBACK_US + 1);
    }

    /// Feeds one event to the real callback on this thread; `true` if it
    /// swallowed the event.
    #[cfg(windows)]
    fn feed(vk: u32, down: bool, time: u32) -> bool {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{KBDLLHOOKSTRUCT, WM_KEYDOWN, WM_KEYUP};
        let mut event = KBDLLHOOKSTRUCT {
            vkCode: vk,
            time,
            ..Default::default()
        };
        let message = if down { WM_KEYDOWN } else { WM_KEYUP };
        // SAFETY: a valid KBDLLHOOKSTRUCT for the duration of the call.
        let result = unsafe {
            platform::keyboard_proc(
                0,
                WPARAM(message as usize),
                LPARAM(&mut event as *mut _ as isize),
            )
        };
        result.0 != 0
    }

    #[cfg(windows)]
    #[test]
    fn real_hook_installs_dispatches_and_uninstalls_live() {
        use crate::ime_guard::GATE;
        use std::sync::mpsc;
        use std::time::Duration;
        let _serial = TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (sender, receiver) = mpsc::channel::<HookEvent>();
        let sender = Mutex::new(sender);
        let hook = KeyboardHook::system();
        hook.attach(
            Arc::new(move |event| {
                let _ = lock(&sender).send(event);
            }),
            Arc::new(|_| false),
        );
        // M4.4 alone: the real hook, no IME guard thread.
        hook.apply(DOUBLE_ONLY).unwrap();
        assert!(hook.status().installed);
        assert_eq!(platform::served_for_test(), DOUBLE_ONLY);
        assert_eq!(GATE.guard_thread(), 0, "no guard for M4.4");
        // A second system hook is refused while this one is installed, and
        // does not disturb it.
        let second = KeyboardHook::system();
        second.attach(Arc::new(|_| {}), Arc::new(|_| false));
        assert!(second.apply(TYPED_ONLY).is_err());
        assert_eq!(platform::served_for_test(), DOUBLE_ONLY);

        // The real callback: a double tap of right Ctrl passes both presses
        // and posts one bare event carrying only the window in front.
        let taps = [(true, 5_000), (false, 5_070), (true, 5_220), (false, 5_290)];
        for (down, time) in taps {
            assert!(!feed(VK_RCONTROL, down, time), "Ctrl is never swallowed");
        }
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            HookEvent::DoubleCtrl { .. }
        ));
        // Another key in between, or taps too far apart: nothing.
        for (vk, down, time) in [
            (VK_LCONTROL, true, 6_000),
            (VK_LCONTROL, false, 6_050),
            (KEY_A, true, 6_100),
            (VK_LCONTROL, true, 6_150),
            (VK_LCONTROL, false, 6_200),
            (VK_LCONTROL, true, 6_900),
            (VK_LCONTROL, false, 6_950),
        ] {
            assert!(!feed(vk, down, time));
        }
        assert!(receiver.recv_timeout(Duration::from_millis(150)).is_err());
        assert_eq!(hook.status().double_ctrl_hits, 1);

        // M4.3 joins the same hook: the guard thread starts.
        hook.apply(BOTH).unwrap();
        assert_ne!(GATE.guard_thread(), 0);
        assert_eq!(platform::served_for_test(), BOTH);
        // No window is a target here: M4.3 lets the key pass (fail-open).
        assert!(!feed(KEY_A, true, 7_000));
        assert!(!feed(KEY_A, false, 7_050));
        // The real post → dispatcher → sink path keeps the typing order.
        let a = KeyText::from_units(&[u16::from(b'a')]).unwrap();
        let b = KeyText::from_units(&[u16::from(b'b')]).unwrap();
        assert!(platform::post_for_test(0x1234, a, true));
        assert!(platform::post_for_test(0x1234, b, false));
        let received: Vec<HookEvent> = (0..2)
            .map(|_| receiver.recv_timeout(Duration::from_secs(2)).unwrap())
            .collect();
        assert_eq!(
            received,
            vec![
                HookEvent::Typed(TypedKey {
                    window: 0x1234,
                    text: "a".into(),
                    first: true
                }),
                HookEvent::Typed(TypedKey {
                    window: 0x1234,
                    text: "b".into(),
                    first: false
                })
            ]
        );
        // M4.4 off, M4.3 on: the taps no longer post anything.
        hook.apply(TYPED_ONLY).unwrap();
        for (down, time) in taps {
            assert!(!feed(VK_RCONTROL, down, time + 5_000));
        }
        assert!(receiver.recv_timeout(Duration::from_millis(150)).is_err());
        // M4.3 off, M4.4 on: the guard stops, the hook stays.
        hook.apply(DOUBLE_ONLY).unwrap();
        assert_eq!(GATE.guard_thread(), 0);
        assert!(hook.is_installed());

        hook.apply(HookFeatures::default()).unwrap();
        assert!(!hook.is_installed());
        assert_eq!(platform::served_for_test(), HookFeatures::default());
        // Unhooked: nothing can be posted any more, and a new hook may start.
        assert!(!platform::post_for_test(0x1234, a, true));
        second.apply(TYPED_ONLY).unwrap();
        second.apply(HookFeatures::default()).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn system_env_translates_keys_without_state_changes() {
        let env = platform::SystemEnv;
        let letter = env.text(0, KEY_A, 0x1E).expect("a letter");
        assert!(letter.text().eq_ignore_ascii_case("a"));
        assert_eq!(env.text(0, VK_F1, 0x3B), None);
        assert_eq!(
            env.text(0, KEY_1, 0x02).map(|text| text.text()),
            Some("1".into())
        );
        // Translating twice gives the same answer (no dead-key state kept).
        assert_eq!(env.text(0, KEY_A, 0x1E), Some(letter));
        assert!(env.now_ms() > 0);
    }

    #[cfg(windows)]
    #[test]
    fn replay_only_types_into_the_window_in_front() {
        // Nothing is in front here: the replay refuses rather than typing
        // into some other window.
        assert!(!replay(0x1234, "a"));
        assert!(!replay(0, ""));
    }
}
