//! M4.1 / M4.2 filter popup: session policy behind a [`FilterBackend`].
//!
//! A hotkey (no keyboard hook) opens a popup of our own while an Explorer
//! window (M4.1) or a file open/save dialog (M4.2) is in front; typing happens
//! in our window, so IME composition is structurally safe. With the optional
//! M4.3 switch on, typing into such a window opens the same popup too
//! ([`Trigger::Typed`], seeded with the typed key). The same session,
//! `filter_engine` and ranking serve both: only the data source and the
//! submit differ.
//!
//! * Explorer: the active tab's items (captured by PIDL) next to whole-disk
//!   FTS5 results; Enter selects or opens the chosen item in that tab.
//! * File dialog: the items of the dialog's current view, read through UIA
//!   and resolved to real names and paths (`uia_dialog`), next to whole-disk
//!   results; Enter writes the item's full path into the dialog's file-name
//!   box and presses Enter (the M4.0 submit). The dialog's own list is never
//!   touched (design §1).
//!
//! Every degraded path is explicit: an elevated target (UIPI, pitfall #6), a
//! virtual folder (#8), a dialog without a file-name box or a readable list,
//! an unreadable view or a timeout produce a notice shown in the popup —
//! nothing fails silently. Self-drawn (Qt/GTK...) dialogs are a silent no-op
//! (#2). The clipboard is only written when the user is told so (a submit that
//! could not be done falls back to "path copied").

use crate::compat::{Rule, Support};
use crate::config::IntegrationSettings;
use crate::filter_engine::{
    filter_folder, folder_rows, global_rows, parse_key, Filtered, Identity, Query, QueryGate,
    Section, Ticket, Usage, UsageMap, FOLDER_LIMIT, GLOBAL_LIMIT,
};
use crate::search::SearchResult;
use crate::shell_explorer::{ExplorerError, FolderItem, FolderView};
use crate::sta_worker::WorkerError;
use crate::uia_dialog::{
    disk_items, resolve_items, DialogError, DialogItems, DialogLocation, DialogTarget, DiskEntry,
    ProbeKey, ProbeReport, SubmitMode, Submitted,
};
use crate::win_context::{ForegroundContext, WindowKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a dialog shape without a readable list is remembered as such.
pub const LISTLESS_TTL: Duration = Duration::from_secs(600);

/// Most items one "select all matches" can put into the Explorer selection.
pub const SELECT_ALL_LIMIT: usize = 1_000;

/// OS services used by the popup (real: `integration::FilterSystemBackend`).
pub trait FilterBackend: Send + Sync {
    fn foreground(&self) -> Option<ForegroundContext>;
    fn snapshot(&self, frame: isize) -> Result<FolderView, ExplorerError>;
    /// `usage_stats` of the items directly inside `folder`.
    fn folder_usage(&self, folder: &Path) -> UsageMap;
    /// Whole-disk search; `None` when cancelled by a newer query.
    fn search(
        &self,
        query: &str,
        limit: usize,
        ticket: Ticket,
    ) -> crate::error::AppResult<Option<Vec<SearchResult>>>;
    /// Path and folder flag of an indexed item.
    fn indexed_item(&self, id: i64) -> Option<(PathBuf, bool)>;
    fn select(
        &self,
        frame: isize,
        folder_pidl: Vec<u8>,
        children: Vec<Vec<u8>>,
        open: bool,
    ) -> Result<(), ExplorerError>;
    fn reveal(&self, frame: isize, path: &Path) -> Result<(), ExplorerError>;
    fn open_path(&self, path: &Path) -> bool;
    fn record_use(&self, path: &str, is_folder: bool);
    /// Compat rule for a dialog shape (hot-reloadable, `compat.toml`).
    fn rule(&self, exe: &str, class: &str) -> Option<Rule>;
    /// Capability probe: the dialog's file-name edit, untouched.
    fn dialog_probe(&self, target: DialogTarget) -> Result<ProbeReport, DialogError>;
    fn dialog_location(&self, hwnd: isize) -> Result<DialogLocation, DialogError>;
    /// Items of the dialog's current view, as shown (UIA).
    fn dialog_items(&self, hwnd: isize) -> Result<DialogItems, DialogError>;
    /// `folder` listed in our process; `None` when unreadable or too slow.
    fn read_folder(&self, folder: &Path) -> Option<(Vec<DiskEntry>, bool)>;
    fn submit_dialog(
        &self,
        target: DialogTarget,
        text: String,
        mode: SubmitMode,
    ) -> Result<Submitted, DialogError>;
    /// Deliberate, announced copy (fail-open fallback of a dialog submit).
    fn copy_text(&self, text: &str) -> bool;
}

/// Why the popup is degraded or an action failed (shown, never swallowed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Notice {
    /// Explorer runs elevated: it cannot be read or driven (UIPI).
    Elevated,
    /// This PC, Libraries, Recycle Bin...: items may lack file paths.
    VirtualFolder,
    AccessDenied,
    AmbiguousTab,
    /// Explorer did not answer within the deadline.
    Timeout,
    /// The view could not be read at all.
    Unavailable,
    /// Only part of a very large folder is listed.
    Truncated,
    /// The tab shows another folder than when the popup opened.
    FolderChanged,
    NotSelected,
    OpenFailed,
    /// The picked whole-disk item no longer exists in the index.
    ItemGone,
    /// The file dialog runs elevated: it cannot be read or written (UIPI).
    DialogElevated,
    /// The file dialog did not answer within the deadline.
    DialogTimeout,
    /// The dialog's list could not be read (custom dialog template).
    DialogUnavailable,
    /// The dialog's list was unreadable; its folder was listed from disk.
    ListedFromDisk,
    /// The dialog shows a location without a file-system path (or has no
    /// address bar): such items are written by name.
    NoFolderPath,
    /// No file-name box was found: Enter copies the path instead.
    NoFileNameBox,
    /// The dialog was closed before the pick could be written.
    DialogClosed,
    /// The dialog did not take the path.
    DialogWriteFailed,
}

impl Notice {
    fn from_error(error: &ExplorerError) -> Self {
        match error {
            ExplorerError::VirtualFolder => Notice::VirtualFolder,
            ExplorerError::AccessDenied => Notice::AccessDenied,
            ExplorerError::AmbiguousTab => Notice::AmbiguousTab,
            ExplorerError::FolderChanged => Notice::FolderChanged,
            ExplorerError::NotSelected => Notice::NotSelected,
            ExplorerError::Worker(WorkerError::Timeout | WorkerError::Saturated) => Notice::Timeout,
            ExplorerError::NoWindow
            | ExplorerError::NotFound
            | ExplorerError::Com(_)
            | ExplorerError::Worker(_) => Notice::Unavailable,
        }
    }

    fn from_dialog_error(error: &DialogError) -> Self {
        match error {
            DialogError::Gone | DialogError::Closed => Notice::DialogClosed,
            DialogError::Worker(WorkerError::Timeout | WorkerError::Saturated) => {
                Notice::DialogTimeout
            }
            DialogError::NoEdit => Notice::NoFileNameBox,
            DialogError::WriteFailed
            | DialogError::SubmitFailed
            | DialogError::NotNavigated
            | DialogError::NoFolder
            | DialogError::NoItemsView
            | DialogError::Worker(_) => Notice::DialogWriteFailed,
        }
    }
}

/// A failed action: what to tell the user and whether the path was copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub notice: Notice,
    pub copied: bool,
}

impl From<Notice> for Failure {
    fn from(notice: Notice) -> Self {
        Self {
            notice,
            copied: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnterAction {
    Select,
    Open,
}

impl EnterAction {
    fn from_setting(value: &str) -> Self {
        if value == "open" {
            EnterAction::Open
        } else {
            EnterAction::Select
        }
    }
}

/// How a row was activated in the popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivateMode {
    /// Enter: the configured action (dialogs: write the path and press Enter).
    Primary,
    /// Ctrl+Enter: the other action (dialogs: write the path only).
    Alternate,
    /// Shift+Enter: select every folder match (multi-selection, Explorer).
    SelectAll,
}

/// Which window the popup works for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Explorer,
    Dialog,
}

/// What opened the popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The popup hotkey: Explorer, and file dialogs unless they have their own.
    Popup,
    /// The file-dialog popup's own hotkey.
    Dialog,
    /// M4.3: a key typed into `window` (Explorer or a file dialog), caught by
    /// the type-to-filter hook. Serves both popups that are switched on.
    Typed { window: isize },
}

/// What the popup shows about its session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    pub session: u64,
    pub target: TargetKind,
    /// The folder is still being read.
    pub loading: bool,
    pub folder_name: String,
    pub folder_path: Option<String>,
    pub item_count: usize,
    pub notices: Vec<Notice>,
    /// Rows can be acted on in the target window: selected in Explorer or
    /// written into the dialog (false when elevated or unreadable).
    pub can_select: bool,
    pub enter_action: EnterAction,
    /// M4.3: the typed key(s) that opened the popup, to prefill its search
    /// box (empty for a hotkey).
    pub seed: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begin {
    /// Every popup this chord serves is switched off.
    Disabled,
    /// The window in front is not one this chord serves: a notice says
    /// where it works.
    NotApplicable {
        explorer: bool,
        dialog: bool,
    },
    /// A self-drawn toolkit dialog or one of our windows: silent no-op.
    Unsupported,
    Started(SessionInfo),
}

/// Work to do after the popup closed (runs off the UI thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Select {
        frame: isize,
        folder_pidl: Vec<u8>,
        children: Vec<Vec<u8>>,
        open: bool,
        used: Vec<(String, bool)>,
    },
    Reveal {
        frame: isize,
        path: PathBuf,
        is_folder: bool,
    },
    Open {
        path: PathBuf,
        is_folder: bool,
    },
    /// Write `text` into the dialog's file-name box (and press Enter).
    Submit {
        target: DialogTarget,
        text: String,
        mode: SubmitMode,
        used: Option<(String, bool)>,
    },
    /// The dialog cannot take it: copy `text` and say why.
    Copy {
        dialog: isize,
        text: String,
        notice: Notice,
    },
}

impl Plan {
    /// Window that should get the focus back when the popup closes.
    pub fn frame(&self) -> Option<isize> {
        match self {
            Plan::Select { frame, .. } | Plan::Reveal { frame, .. } => Some(*frame),
            Plan::Submit { target, .. } => Some(target.hwnd),
            Plan::Copy { dialog, .. } => Some(*dialog),
            Plan::Open { .. } => None,
        }
    }
}

/// Where a session's rows go.
#[derive(Debug, Clone)]
enum Source {
    Explorer,
    /// `can_write`: a file-name edit was found by the capability probe.
    Dialog {
        target: DialogTarget,
        can_write: bool,
    },
}

struct Session {
    id: u64,
    /// Explorer frame or file dialog.
    window: isize,
    source: Source,
    elevated: bool,
    loading: bool,
    view: Option<Arc<FolderView>>,
    usage: Arc<UsageMap>,
    identities: Arc<HashSet<Identity>>,
    notices: Vec<Notice>,
    last_query: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Settings {
    explorer: bool,
    dialog: bool,
    /// The dialog popup answers the shared popup chord.
    dialog_shares_hotkey: bool,
    enter_action: EnterAction,
}

impl Settings {
    fn from(settings: &IntegrationSettings) -> Self {
        Self {
            explorer: settings.enabled && settings.explorer_filter,
            dialog: settings.enabled && settings.dialog_filter,
            dialog_shares_hotkey: !settings.dialog_filter_has_own_hotkey(),
            enter_action: EnterAction::from_setting(&settings.filter_enter_action),
        }
    }

    /// Which targets `trigger` opens the popup for: `(explorer, dialog)`.
    fn serves(&self, trigger: Trigger) -> (bool, bool) {
        match trigger {
            Trigger::Popup => (self.explorer, self.dialog && self.dialog_shares_hotkey),
            Trigger::Dialog => (false, self.dialog),
            Trigger::Typed { .. } => (self.explorer, self.dialog),
        }
    }
}

/// What a dialog load found, before it is stored in the session.
struct DialogLoad {
    view: Option<FolderView>,
    can_write: bool,
    notices: Vec<Notice>,
}

pub struct ExplorerFilter<B: FilterBackend> {
    backend: B,
    settings: Mutex<Settings>,
    session: Mutex<Option<Session>>,
    gate: QueryGate,
    next_session: AtomicU64,
    /// Capability cache (pitfall #2): dialog shapes (exe + class + edit
    /// AutomationIds) whose view exposed no readable list, so the next popup
    /// skips the UIA walk. A shape that lists again is dropped from it.
    listless_dialogs: Mutex<HashMap<ProbeKey, Instant>>,
}

impl<B: FilterBackend> ExplorerFilter<B> {
    pub fn new(backend: B, settings: &IntegrationSettings) -> Self {
        Self {
            backend,
            settings: Mutex::new(Settings::from(settings)),
            session: Mutex::new(None),
            gate: QueryGate::default(),
            next_session: AtomicU64::new(1),
            listless_dialogs: Mutex::new(HashMap::new()),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Applies settings live; switching a popup off ends its open session.
    pub fn apply_settings(&self, settings: &IntegrationSettings) {
        let next = Settings::from(settings);
        *lock(&self.settings) = next;
        let mut session = lock(&self.session);
        let still_enabled = session.as_ref().is_none_or(|session| match session.source {
            Source::Explorer => next.explorer,
            Source::Dialog { .. } => next.dialog,
        });
        if !still_enabled {
            *session = None;
        }
    }

    /// The Explorer popup (M4.1) is on.
    pub fn is_enabled(&self) -> bool {
        lock(&self.settings).explorer
    }

    /// The file-dialog popup (M4.2) is on.
    pub fn is_dialog_enabled(&self) -> bool {
        lock(&self.settings).dialog
    }

    /// Id of the open session, if any.
    pub fn current_session(&self) -> Option<u64> {
        lock(&self.session).as_ref().map(|session| session.id)
    }

    /// Explorer frame or file dialog of session `id`.
    pub fn session_frame(&self, id: u64) -> Option<isize> {
        lock(&self.session)
            .as_ref()
            .filter(|session| session.id == id)
            .map(|session| session.window)
    }

    /// Dialog shapes remembered as having no readable list.
    pub fn listless_shapes(&self) -> usize {
        lock(&self.listless_dialogs).len()
    }

    /// Starts a session for the window in front. Cheap: the folder is read by
    /// [`Self::load`] after the popup is already visible.
    pub fn begin(&self, trigger: Trigger) -> Begin {
        let settings = *lock(&self.settings);
        let (explorer, dialog) = settings.serves(trigger);
        if !explorer && !dialog {
            return Begin::Disabled;
        }
        let not_applicable = Begin::NotApplicable { explorer, dialog };
        let Some(context) = self.backend.foreground() else {
            return not_applicable;
        };
        if let Trigger::Typed { window } = trigger {
            // Main-thread re-check of what the hook saw: the same window is
            // still in front, and it is one the popup can act on.
            if context.hwnd != window {
                return not_applicable;
            }
            if !self.accepts_typed(&context) {
                return Begin::Unsupported;
            }
        }
        let source = match context.kind {
            WindowKind::Explorer if explorer => Source::Explorer,
            WindowKind::LegacyDialog | WindowKind::CommonItemDialog if dialog => {
                let rule = self
                    .backend
                    .rule(&context.exe_name, &context.class_name)
                    .filter(|rule| rule.support == Support::Supported);
                let Some(rule) = rule else {
                    return Begin::Unsupported;
                };
                Source::Dialog {
                    target: DialogTarget {
                        hwnd: context.hwnd,
                        exe: context.exe_name.clone(),
                        class: context.class_name.clone(),
                        rule,
                    },
                    can_write: !context.uipi_blocked,
                }
            }
            WindowKind::Incompatible | WindowKind::Own => return Begin::Unsupported,
            _ => return not_applicable,
        };
        let id = self.next_session.fetch_add(1, Ordering::SeqCst);
        self.gate.new_epoch();
        let elevated = context.uipi_blocked;
        let notices = match (&source, elevated) {
            (Source::Explorer, true) => vec![Notice::Elevated],
            (Source::Dialog { .. }, true) => vec![Notice::DialogElevated],
            (_, false) => Vec::new(),
        };
        let session = Session {
            id,
            window: context.hwnd,
            source,
            elevated,
            loading: !elevated,
            view: None,
            usage: Arc::new(UsageMap::new()),
            identities: Arc::new(HashSet::new()),
            notices,
            last_query: String::new(),
        };
        let info = info_of(&session, settings.enter_action);
        *lock(&self.session) = Some(session);
        Begin::Started(info)
    }

    /// M4.3: typing into this window may open the popup — an Explorer window
    /// or a supported file dialog whose popup is switched on and that runs
    /// at our integrity level (an elevated target could not be acted on, so
    /// its keys are never taken).
    pub fn accepts_typed(&self, context: &ForegroundContext) -> bool {
        let settings = *lock(&self.settings);
        if context.uipi_blocked {
            return false;
        }
        match context.kind {
            WindowKind::Explorer => settings.explorer,
            WindowKind::LegacyDialog | WindowKind::CommonItemDialog => {
                settings.dialog
                    && self
                        .backend
                        .rule(&context.exe_name, &context.class_name)
                        .is_some_and(|rule| rule.support == Support::Supported)
            }
            _ => false,
        }
    }

    /// Reads the target's folder for session `id` (bounded cross-process
    /// calls). Returns the updated session info, or `None` if it is gone.
    pub fn load(&self, id: u64) -> Option<SessionInfo> {
        let (window, source, elevated) = {
            let guard = lock(&self.session);
            let session = guard.as_ref().filter(|session| session.id == id)?;
            (session.window, session.source.clone(), session.elevated)
        };
        let mut notices = Vec::new();
        let mut view = None;
        let mut can_write = None;
        if !elevated {
            match source {
                Source::Explorer => match self.backend.snapshot(window) {
                    Ok(snapshot) => {
                        if snapshot.folder_path.is_none() {
                            notices.push(Notice::VirtualFolder);
                        }
                        if snapshot.truncated {
                            notices.push(Notice::Truncated);
                        }
                        view = Some(snapshot);
                    }
                    Err(error) => {
                        tracing::info!(kind = ?Notice::from_error(&error), "explorer view unavailable");
                        notices.push(Notice::from_error(&error));
                    }
                },
                Source::Dialog { target, .. } => {
                    let loaded = self.load_dialog(target);
                    notices = loaded.notices;
                    view = loaded.view;
                    can_write = Some(loaded.can_write);
                }
            }
        }
        let usage = view
            .as_ref()
            .and_then(|view| view.folder_path.as_deref())
            .map(|folder| self.backend.folder_usage(folder))
            .unwrap_or_default();
        let enter_action = lock(&self.settings).enter_action;
        let mut guard = lock(&self.session);
        let session = guard.as_mut().filter(|session| session.id == id)?;
        session.loading = false;
        session.notices.extend(notices);
        if let (
            Source::Dialog {
                can_write: slot, ..
            },
            Some(found),
        ) = (&mut session.source, can_write)
        {
            *slot = found;
        }
        let view = view.map(Arc::new);
        if let Some(view) = &view {
            session.identities = Arc::new(view.items.iter().map(FolderItem::identity).collect());
        }
        session.view = view;
        session.usage = Arc::new(usage);
        Some(info_of(session, enter_action))
    }

    /// Dialog side of [`Self::load`]: capability probe (file-name edit),
    /// location, then the view's items — through UIA, resolved against the
    /// folder listed in our process, or the plain folder listing when the
    /// dialog's list cannot be read. Each read is one bounded worker call.
    fn load_dialog(&self, target: DialogTarget) -> DialogLoad {
        fn note(notices: &mut Vec<Notice>, notice: Notice) {
            if !notices.contains(&notice) {
                notices.push(notice);
            }
        }
        let hwnd = target.hwnd;
        let mut notices = Vec::new();
        let (can_write, shape) = match self.backend.dialog_probe(target.clone()) {
            Ok(report) => (
                report.chosen.is_some(),
                Some(ProbeKey::new(&target.exe, &target.class, &report.edits)),
            ),
            Err(error) => {
                note(&mut notices, Notice::from_dialog_error(&error));
                (false, None)
            }
        };
        if !can_write {
            note(&mut notices, Notice::NoFileNameBox);
        }
        let location = match self.backend.dialog_location(hwnd) {
            Ok(location) => location,
            Err(error) => {
                note(&mut notices, Notice::from_dialog_error(&error));
                DialogLocation::default()
            }
        };
        let known_listless = shape.as_ref().is_some_and(|shape| {
            lock(&self.listless_dialogs)
                .get(shape)
                .is_some_and(|since| since.elapsed() < LISTLESS_TTL)
        });
        let items = if known_listless {
            Err(DialogError::NoItemsView)
        } else {
            self.backend.dialog_items(hwnd)
        };
        if let Some(shape) = shape.filter(|_| !known_listless) {
            let mut listless = lock(&self.listless_dialogs);
            match &items {
                Err(DialogError::NoItemsView) => {
                    listless.insert(shape, Instant::now());
                }
                Ok(_) => {
                    listless.remove(&shape);
                }
                Err(_) => {}
            }
        }
        let folder = location.folder.clone();
        let disk = folder
            .as_deref()
            .and_then(|folder| self.backend.read_folder(folder));
        let (items, truncated) = match (items, &folder, &disk) {
            (Ok(listed), _, _) => {
                let entries = disk.as_ref().map_or(&[][..], |(entries, _)| entries);
                (
                    resolve_items(&listed.items, folder.as_deref(), entries),
                    listed.truncated,
                )
            }
            (Err(_), Some(folder), Some((entries, cut))) => {
                note(&mut notices, Notice::ListedFromDisk);
                (disk_items(folder, entries), *cut)
            }
            (Err(error), _, _) => {
                tracing::info!(error = %error, "dialog view unavailable");
                note(
                    &mut notices,
                    match error {
                        DialogError::Worker(_) => Notice::DialogTimeout,
                        DialogError::Gone => Notice::DialogClosed,
                        _ => Notice::DialogUnavailable,
                    },
                );
                return DialogLoad {
                    view: None,
                    can_write,
                    notices,
                };
            }
        };
        if truncated {
            note(&mut notices, Notice::Truncated);
        }
        if items.iter().any(|item| item.path.is_none()) {
            note(&mut notices, Notice::NoFolderPath);
        }
        DialogLoad {
            view: Some(FolderView {
                frame: hwnd,
                folder_pidl: Vec::new(),
                folder_name: location.label,
                folder_path: folder,
                items,
                truncated,
            }),
            can_write,
            notices,
        }
    }

    pub fn info(&self, id: u64) -> Option<SessionInfo> {
        let enter_action = lock(&self.settings).enter_action;
        lock(&self.session)
            .as_ref()
            .filter(|session| session.id == id)
            .map(|session| info_of(session, enter_action))
    }

    /// Filters for `text`. `None` when the session is gone or `generation`
    /// was superseded (before, during or after the whole-disk query).
    pub fn query(&self, id: u64, generation: u32, text: &str) -> Option<Filtered> {
        self.query_with_progress(id, generation, text, |_| {})
    }

    /// Publish the in-memory folder matches before waiting for disk search.
    pub fn query_with_progress(
        &self,
        id: u64,
        generation: u32,
        text: &str,
        progress: impl FnOnce(&Filtered),
    ) -> Option<Filtered> {
        let (view, usage, identities) = {
            let mut guard = lock(&self.session);
            let session = guard.as_mut().filter(|session| session.id == id)?;
            session.last_query = text.to_owned();
            (
                session.view.clone(),
                Arc::clone(&session.usage),
                Arc::clone(&session.identities),
            )
        };
        let ticket = self.gate.admit(generation)?;
        let query = Query::parse(text);
        let (folder, folder_total) = match &view {
            Some(view) => {
                let (hits, total) = filter_folder(&view.items, &query, &usage, FOLDER_LIMIT);
                (folder_rows(&view.items, hits), total)
            }
            None => (Vec::new(), 0),
        };
        let mut global_error = None;
        let global = if query.is_empty() {
            Vec::new()
        } else {
            if !ticket.is_current() {
                return None;
            }
            progress(&Filtered {
                global_error: None,
                generation: u64::from(generation),
                folder: folder.clone(),
                folder_total,
                global: Vec::new(),
            });
            let hits = match self
                .backend
                .search(query.text(), GLOBAL_LIMIT * 2, ticket.clone())
            {
                Ok(hits) => hits?,
                Err(error) => {
                    global_error = Some(error.to_string());
                    Vec::new()
                }
            };
            global_rows(hits, &identities, &query, GLOBAL_LIMIT)
        };
        ticket.is_current().then_some(Filtered {
            global_error,
            generation: u64::from(generation),
            folder,
            folder_total,
            global,
        })
    }

    /// Turns a row activation into a [`Plan`] and ends the session. The
    /// caller hides the popup, hands focus back, then runs [`Self::execute`].
    pub fn activate(&self, id: u64, key: &str, mode: ActivateMode) -> Result<Plan, Notice> {
        let enter_action = lock(&self.settings).enter_action;
        let session = {
            let mut guard = lock(&self.session);
            if guard.as_ref().is_none_or(|session| session.id != id) {
                return Err(Notice::Unavailable);
            }
            guard.take().ok_or(Notice::Unavailable)?
        };
        if let Source::Dialog { target, can_write } = &session.source {
            return self.activate_dialog(&session, target, *can_write, key, mode);
        }
        let open = match (mode, enter_action) {
            (ActivateMode::SelectAll, _) => false,
            (ActivateMode::Primary, action) => action == EnterAction::Open,
            (ActivateMode::Alternate, action) => action == EnterAction::Select,
        };
        let (section, number) = parse_key(key).ok_or(Notice::Unavailable)?;
        match section {
            Section::Folder => {
                let view = session.view.as_ref().ok_or(Notice::Unavailable)?;
                let index = usize::try_from(number).map_err(|_| Notice::Unavailable)?;
                if index >= view.items.len() {
                    return Err(Notice::Unavailable);
                }
                let chosen: Vec<usize> = if mode == ActivateMode::SelectAll {
                    let query = Query::parse(&session.last_query);
                    let (hits, _) =
                        filter_folder(&view.items, &query, &session.usage, SELECT_ALL_LIMIT);
                    let mut chosen: Vec<usize> = hits.into_iter().map(|hit| hit.index).collect();
                    // The row the user is on becomes the focused one.
                    chosen.retain(|other| *other != index);
                    chosen.insert(0, index);
                    chosen
                } else {
                    vec![index]
                };
                // A bulk selection is not a "use" of every item.
                let used = if mode == ActivateMode::SelectAll {
                    Vec::new()
                } else {
                    chosen
                        .iter()
                        .filter_map(|index| {
                            let item = &view.items[*index];
                            item.path.clone().map(|path| (path, item.is_folder))
                        })
                        .collect()
                };
                Ok(Plan::Select {
                    frame: session.window,
                    folder_pidl: view.folder_pidl.clone(),
                    children: chosen
                        .iter()
                        .map(|index| view.items[*index].pidl.clone())
                        .collect(),
                    open,
                    used,
                })
            }
            Section::Global => {
                let (path, is_folder) =
                    self.backend.indexed_item(number).ok_or(Notice::ItemGone)?;
                // An elevated Explorer cannot be driven (UIPI): open instead.
                if open || session.elevated {
                    Ok(Plan::Open { path, is_folder })
                } else {
                    Ok(Plan::Reveal {
                        frame: session.window,
                        path,
                        is_folder,
                    })
                }
            }
        }
    }

    /// A dialog pick: its full path (or, for an item the dialog shows
    /// without a file-system path, its name, which the dialog resolves in its
    /// own folder) goes into the file-name box. Folders are navigated to and
    /// confirmed, files are the dialog's to accept; Ctrl+Enter only writes.
    fn activate_dialog(
        &self,
        session: &Session,
        target: &DialogTarget,
        can_write: bool,
        key: &str,
        mode: ActivateMode,
    ) -> Result<Plan, Notice> {
        let (section, number) = parse_key(key).ok_or(Notice::Unavailable)?;
        let (text, path, is_folder) = match section {
            Section::Folder => {
                let view = session.view.as_ref().ok_or(Notice::Unavailable)?;
                let item = usize::try_from(number)
                    .ok()
                    .and_then(|index| view.items.get(index))
                    .ok_or(Notice::Unavailable)?;
                match &item.path {
                    Some(path) => (path.clone(), Some(path.clone()), item.is_folder),
                    None => (item.display_name.clone(), None, item.is_folder),
                }
            }
            Section::Global => {
                let (path, is_folder) =
                    self.backend.indexed_item(number).ok_or(Notice::ItemGone)?;
                let path = path.to_string_lossy().into_owned();
                (path.clone(), Some(path), is_folder)
            }
        };
        if session.elevated || !can_write {
            return Ok(Plan::Copy {
                dialog: target.hwnd,
                text,
                notice: if session.elevated {
                    Notice::DialogElevated
                } else {
                    Notice::NoFileNameBox
                },
            });
        }
        let mode = match mode {
            ActivateMode::Alternate => SubmitMode::WriteOnly,
            // Only a known folder path can be confirmed as a navigation.
            _ if is_folder && path.is_some() => SubmitMode::Navigate,
            _ => SubmitMode::Accept,
        };
        Ok(Plan::Submit {
            target: target.clone(),
            text,
            mode,
            used: path.map(|path| (path, is_folder)),
        })
    }

    /// Runs a plan (bounded calls) and records usage on success. A dialog
    /// submit that fails falls back to copying the path (fail-open).
    pub fn execute(&self, plan: Plan) -> Result<(), Failure> {
        match plan {
            Plan::Select {
                frame,
                folder_pidl,
                children,
                open,
                used,
            } => {
                self.backend
                    .select(frame, folder_pidl, children, open)
                    .map_err(|error| Notice::from_error(&error))?;
                for (path, is_folder) in used {
                    self.backend.record_use(&path, is_folder);
                }
                Ok(())
            }
            Plan::Reveal {
                frame,
                path,
                is_folder,
            } => {
                self.backend
                    .reveal(frame, &path)
                    .map_err(|error| Notice::from_error(&error))?;
                self.backend.record_use(&path.to_string_lossy(), is_folder);
                Ok(())
            }
            Plan::Open { path, is_folder } => {
                if !self.backend.open_path(&path) {
                    return Err(Notice::OpenFailed.into());
                }
                self.backend.record_use(&path.to_string_lossy(), is_folder);
                Ok(())
            }
            Plan::Submit {
                target,
                text,
                mode,
                used,
            } => match self.backend.submit_dialog(target, text.clone(), mode) {
                Ok(outcome) => {
                    tracing::debug!(outcome = ?outcome, "dialog pick submitted");
                    if let Some((path, is_folder)) = used {
                        self.backend.record_use(&path, is_folder);
                    }
                    Ok(())
                }
                Err(error) => {
                    tracing::info!(error = %error, "dialog pick not submitted");
                    Err(Failure {
                        notice: Notice::from_dialog_error(&error),
                        copied: self.backend.copy_text(&text),
                    })
                }
            },
            Plan::Copy { text, notice, .. } => Err(Failure {
                notice,
                copied: self.backend.copy_text(&text),
            }),
        }
    }

    /// Ends session `id`; returns the window to hand focus back to.
    pub fn close(&self, id: u64) -> Option<isize> {
        let mut guard = lock(&self.session);
        if guard.as_ref().is_some_and(|session| session.id == id) {
            return guard.take().map(|session| session.window);
        }
        None
    }

    /// Ends whatever session is open (popup lost focus, feature switched off).
    pub fn end_session(&self) -> Option<isize> {
        lock(&self.session).take().map(|session| session.window)
    }
}

fn info_of(session: &Session, enter_action: EnterAction) -> SessionInfo {
    let view = session.view.as_deref();
    let (target, writable) = match &session.source {
        Source::Explorer => (TargetKind::Explorer, true),
        Source::Dialog { can_write, .. } => (TargetKind::Dialog, *can_write),
    };
    SessionInfo {
        session: session.id,
        target,
        loading: session.loading,
        folder_name: view
            .map(|view| view.folder_name.clone())
            .unwrap_or_default(),
        folder_path: view
            .and_then(|view| view.folder_path.as_ref())
            .map(|path| path.to_string_lossy().into_owned()),
        item_count: view.map_or(0, |view| view.items.len()),
        notices: session.notices.clone(),
        can_select: !session.elevated
            && writable
            && match target {
                TargetKind::Explorer => session.loading || view.is_some(),
                // Whole-disk rows can be written even without a folder list.
                TargetKind::Dialog => true,
            },
        enter_action,
        seed: String::new(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Builds the usage map for a folder from `(path, open_count, hours)` rows.
pub fn usage_map(rows: Vec<(String, i64, i64)>) -> UsageMap {
    rows.into_iter()
        .map(|(path, open_count, recency_hours)| {
            (
                Identity::of(Some(&path), &[]),
                Usage {
                    open_count,
                    recency_hours,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uia_dialog::{EditCandidate, ListedItem};
    use std::collections::HashMap;

    /// Scripted OS: answers from fields and records every side effect.
    struct Script {
        foreground: Mutex<Option<ForegroundContext>>,
        snapshot: Mutex<Result<FolderView, ExplorerError>>,
        hits: Vec<SearchResult>,
        cancel_search: Mutex<bool>,
        fail_search: Mutex<bool>,
        indexed: HashMap<i64, (PathBuf, bool)>,
        select_error: Mutex<Option<ExplorerError>>,
        probe: Mutex<Result<ProbeReport, DialogError>>,
        location: Mutex<Result<DialogLocation, DialogError>>,
        items: Mutex<Result<DialogItems, DialogError>>,
        disk: Mutex<Option<(Vec<DiskEntry>, bool)>>,
        submit: Mutex<Result<Submitted, DialogError>>,
        log: Mutex<Vec<String>>,
    }

    impl Script {
        fn log(&self, entry: String) {
            self.log.lock().unwrap().push(entry);
        }

        fn entries(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl FilterBackend for Script {
        fn foreground(&self) -> Option<ForegroundContext> {
            self.foreground.lock().unwrap().clone()
        }
        fn snapshot(&self, frame: isize) -> Result<FolderView, ExplorerError> {
            self.log(format!("snapshot {frame}"));
            self.snapshot.lock().unwrap().clone()
        }
        fn folder_usage(&self, folder: &Path) -> UsageMap {
            self.log(format!("usage {}", folder.display()));
            usage_map(vec![(r"C:\Work\zeta plan.txt".into(), 9, 1)])
        }
        fn search(
            &self,
            query: &str,
            limit: usize,
            ticket: Ticket,
        ) -> crate::error::AppResult<Option<Vec<SearchResult>>> {
            assert!(ticket.is_current(), "search must run with a live ticket");
            self.log(format!("search {query} {limit}"));
            if *self.cancel_search.lock().unwrap() {
                return Ok(None);
            }
            if *self.fail_search.lock().unwrap() {
                return Err(crate::error::AppError::State("index unavailable".into()));
            }
            Ok(Some(self.hits.clone()))
        }
        fn indexed_item(&self, id: i64) -> Option<(PathBuf, bool)> {
            self.indexed.get(&id).cloned()
        }
        fn select(
            &self,
            frame: isize,
            folder_pidl: Vec<u8>,
            children: Vec<Vec<u8>>,
            open: bool,
        ) -> Result<(), ExplorerError> {
            let names: Vec<String> = children
                .iter()
                .map(|pidl| String::from_utf8_lossy(pidl).into_owned())
                .collect();
            self.log(format!(
                "select {frame} {} [{}] open={open}",
                String::from_utf8_lossy(&folder_pidl),
                names.join(",")
            ));
            match self.select_error.lock().unwrap().clone() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
        fn reveal(&self, frame: isize, path: &Path) -> Result<(), ExplorerError> {
            self.log(format!("reveal {frame} {}", path.display()));
            Ok(())
        }
        fn open_path(&self, path: &Path) -> bool {
            self.log(format!("open {}", path.display()));
            true
        }
        fn record_use(&self, path: &str, is_folder: bool) {
            self.log(format!("used {path} {is_folder}"));
        }
        fn rule(&self, exe: &str, class: &str) -> Option<Rule> {
            crate::compat::resolve(&crate::compat::default_rules(), exe, class).cloned()
        }
        fn dialog_probe(&self, target: DialogTarget) -> Result<ProbeReport, DialogError> {
            self.log(format!("probe {}", target.hwnd));
            self.probe.lock().unwrap().clone()
        }
        fn dialog_location(&self, hwnd: isize) -> Result<DialogLocation, DialogError> {
            self.log(format!("location {hwnd}"));
            self.location.lock().unwrap().clone()
        }
        fn dialog_items(&self, hwnd: isize) -> Result<DialogItems, DialogError> {
            self.log(format!("items {hwnd}"));
            self.items.lock().unwrap().clone()
        }
        fn read_folder(&self, folder: &Path) -> Option<(Vec<DiskEntry>, bool)> {
            self.log(format!("disk {}", folder.display()));
            self.disk.lock().unwrap().clone()
        }
        fn submit_dialog(
            &self,
            target: DialogTarget,
            text: String,
            mode: SubmitMode,
        ) -> Result<Submitted, DialogError> {
            self.log(format!("submit {} {text} {mode:?}", target.hwnd));
            self.submit.lock().unwrap().clone()
        }
        fn copy_text(&self, text: &str) -> bool {
            self.log(format!("copy {text}"));
            true
        }
    }

    fn explorer(elevated: bool) -> ForegroundContext {
        ForegroundContext {
            hwnd: 77,
            kind: WindowKind::Explorer,
            class_name: "CabinetWClass".into(),
            exe_name: "explorer.exe".into(),
            uipi_blocked: elevated,
        }
    }

    fn item(name: &str, is_folder: bool) -> FolderItem {
        FolderItem {
            // The fake PIDL is the name, so logs stay readable.
            pidl: name.as_bytes().to_vec(),
            display_name: name.trim_end_matches(".docx").into(),
            file_name: name.into(),
            path: Some(format!(r"C:\Work\{name}")),
            is_folder,
        }
    }

    fn view() -> FolderView {
        FolderView {
            frame: 77,
            folder_pidl: b"WORK".to_vec(),
            folder_name: "Work".into(),
            folder_path: Some(PathBuf::from(r"C:\Work")),
            items: vec![
                item("Plan.docx", false),
                item("notes.txt", false),
                item("Plans archive", true),
                item("zeta plan.txt", false),
            ],
            truncated: false,
        }
    }

    fn hit(id: i64, path: &str) -> SearchResult {
        SearchResult {
            id,
            kind: "file".into(),
            name: Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            path: path.into(),
            score: 0,
        }
    }

    fn script() -> Script {
        Script {
            foreground: Mutex::new(Some(explorer(false))),
            snapshot: Mutex::new(Ok(view())),
            hits: vec![hit(1, r"C:\Work\Plan.docx"), hit(2, r"D:\Backup\Plan.docx")],
            cancel_search: Mutex::new(false),
            fail_search: Mutex::new(false),
            indexed: HashMap::from([
                (2, (PathBuf::from(r"D:\Backup\Plan.docx"), false)),
                (3, (PathBuf::from(r"D:\Projects"), true)),
            ]),
            select_error: Mutex::new(None),
            probe: Mutex::new(Ok(ProbeReport {
                edits: vec![EditCandidate {
                    automation_id: "1148".into(),
                    hwnd: 5,
                    enabled: true,
                    offscreen: false,
                }],
                chosen: Some("1148".into()),
                uia_available: true,
                has_breadcrumb: true,
            })),
            location: Mutex::new(Ok(DialogLocation {
                folder: Some(PathBuf::from(r"C:\Work")),
                label: "Work".into(),
            })),
            items: Mutex::new(Ok(DialogItems {
                items: ["Plan", "notes.txt", "Plans archive", "zeta plan"]
                    .iter()
                    .map(|name| ListedItem {
                        name: name.to_string(),
                        value: String::new(),
                    })
                    .collect(),
                truncated: false,
            })),
            disk: Mutex::new(Some((
                vec![
                    disk_entry("Plan.docx", false),
                    disk_entry("notes.txt", false),
                    disk_entry("Plans archive", true),
                    disk_entry("zeta plan.txt", false),
                    disk_entry("desktop.ini", false),
                ],
                false,
            ))),
            submit: Mutex::new(Ok(Submitted::Accepted)),
            log: Mutex::new(Vec::new()),
        }
    }

    fn disk_entry(name: &str, is_dir: bool) -> DiskEntry {
        DiskEntry {
            name: name.into(),
            is_dir,
            hidden: name == "desktop.ini",
        }
    }

    fn started(filter: &ExplorerFilter<Script>) -> SessionInfo {
        match filter.begin(Trigger::Popup) {
            Begin::Started(info) => info,
            other => panic!("expected a session, got {other:?}"),
        }
    }

    fn keys(rows: &[crate::filter_engine::Row]) -> Vec<&str> {
        rows.iter().map(|row| row.key.as_str()).collect()
    }

    #[test]
    fn only_explorer_in_front_opens_the_popup_and_switches_apply_live() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        *filter.backend().foreground.lock().unwrap() = Some(ForegroundContext {
            kind: WindowKind::Other,
            ..explorer(false)
        });
        let both = Begin::NotApplicable {
            explorer: true,
            dialog: true,
        };
        assert_eq!(filter.begin(Trigger::Popup), both);
        *filter.backend().foreground.lock().unwrap() = None;
        assert_eq!(filter.begin(Trigger::Popup), both);

        *filter.backend().foreground.lock().unwrap() = Some(explorer(false));
        let info = started(&filter);
        assert!(info.loading && info.can_select);
        assert_eq!(info.target, TargetKind::Explorer);
        assert_eq!(info.enter_action, EnterAction::Select);
        assert_eq!(filter.current_session(), Some(info.session));

        // Switching M4.1 off ends the open session; the shared chord now
        // only serves file dialogs.
        let off = IntegrationSettings {
            explorer_filter: false,
            ..Default::default()
        };
        filter.apply_settings(&off);
        assert_eq!(filter.current_session(), None);
        assert_eq!(
            filter.begin(Trigger::Popup),
            Begin::NotApplicable {
                explorer: false,
                dialog: true
            }
        );
        filter.apply_settings(&IntegrationSettings {
            dialog_filter: false,
            ..off
        });
        assert_eq!(filter.begin(Trigger::Popup), Begin::Disabled);
        // The M4 master switch covers it too.
        filter.apply_settings(&IntegrationSettings {
            enabled: false,
            ..Default::default()
        });
        assert_eq!(filter.begin(Trigger::Popup), Begin::Disabled);
        filter.apply_settings(&IntegrationSettings::default());
        assert!(matches!(filter.begin(Trigger::Popup), Begin::Started(_)));
        // Nothing was read before `load`.
        assert!(filter.backend().entries().is_empty());
    }

    #[test]
    fn folder_results_are_published_before_whole_disk_search() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session).unwrap();
        let mut emitted = false;
        let result = filter
            .query_with_progress(session, 1, "plan", |partial| {
                assert!(!partial.folder.is_empty());
                assert!(partial.global.is_empty());
                assert!(filter
                    .backend()
                    .entries()
                    .iter()
                    .all(|entry| !entry.starts_with("search ")));
                emitted = true;
            })
            .unwrap();
        assert!(emitted);
        assert!(!result.global.is_empty());
    }

    #[test]
    fn index_search_failure_is_reported_without_losing_folder_matches() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session).unwrap();
        *filter.backend().fail_search.lock().unwrap() = true;
        let result = filter.query(session, 1, "plan").unwrap();
        assert!(!result.folder.is_empty());
        assert!(result.global.is_empty());
        assert!(result.global_error.unwrap().contains("index unavailable"));
        *filter.backend().fail_search.lock().unwrap() = false;
        assert!(filter
            .query(session, 2, "plan")
            .unwrap()
            .global_error
            .is_none());
    }

    #[test]
    fn lists_folder_and_whole_disk_sections_without_duplicates() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        let info = filter.load(session).unwrap();
        assert!(!info.loading && info.notices.is_empty());
        assert_eq!((info.folder_name.as_str(), info.item_count), ("Work", 4));
        assert_eq!(info.folder_path.as_deref(), Some(r"C:\Work"));

        let result = filter.query(session, 1, "plan").unwrap();
        // "Plan.docx" exact stem; "zeta plan" is lifted by usage but stays in
        // its tier below the prefix match "Plans archive".
        assert_eq!(keys(&result.folder), vec!["f0", "f2", "f3"]);
        assert_eq!(result.folder_total, 3);
        assert_eq!(result.folder[0].detail, "Plan.docx");
        // The copy inside the folder is not repeated in the whole-disk list.
        assert_eq!(keys(&result.global), vec!["g2"]);

        // An empty query lists the folder in view order and skips FTS5.
        let before = filter.backend().entries().len();
        let empty = filter.query(session, 2, "").unwrap();
        assert_eq!(keys(&empty.folder), vec!["f0", "f1", "f2", "f3"]);
        assert!(empty.global.is_empty());
        assert_eq!(filter.backend().entries().len(), before);
        assert_eq!(
            filter.backend().entries(),
            vec![
                "snapshot 77".to_string(),
                r"usage C:\Work".to_string(),
                format!("search plan {}", GLOBAL_LIMIT * 2),
            ]
        );
    }

    #[test]
    fn late_generations_other_sessions_and_cancelled_searches_yield_nothing() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session);
        assert!(filter.query(session, 3, "plan").is_some());
        // The response to an older keystroke arrives late: refused.
        assert!(filter.query(session, 2, "pla").is_none());
        assert!(filter.query(session + 1, 4, "plan").is_none());
        *filter.backend().cancel_search.lock().unwrap() = true;
        assert!(filter.query(session, 5, "plan").is_none());
        // Folder-only queries never need the database.
        assert!(filter.query(session, 6, "").is_some());
        // A new session restarts numbering.
        filter.close(session);
        *filter.backend().cancel_search.lock().unwrap() = false;
        let next = started(&filter).session;
        filter.load(next);
        assert_eq!(filter.query(next, 1, "notes").unwrap().generation, 1);
    }

    #[test]
    fn enter_selects_by_pidl_and_the_alternate_key_opens() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session);
        let plan = filter
            .activate(session, "f0", ActivateMode::Primary)
            .unwrap();
        assert_eq!(plan.frame(), Some(77));
        // The session is over; a second Enter from a stale popup is refused.
        assert_eq!(
            filter.activate(session, "f0", ActivateMode::Primary),
            Err(Notice::Unavailable)
        );
        filter.execute(plan).unwrap();
        assert_eq!(
            filter.backend().entries()[2..],
            [
                "select 77 WORK [Plan.docx] open=false".to_string(),
                r"used C:\Work\Plan.docx false".to_string(),
            ]
        );

        let session = started(&filter).session;
        filter.load(session);
        let plan = filter
            .activate(session, "f2", ActivateMode::Alternate)
            .unwrap();
        assert!(matches!(plan, Plan::Select { open: true, .. }));

        // With "open" configured, Enter opens and Ctrl+Enter selects.
        filter.apply_settings(&IntegrationSettings {
            filter_enter_action: "open".into(),
            ..Default::default()
        });
        let info = started(&filter);
        assert_eq!(info.enter_action, EnterAction::Open);
        filter.load(info.session);
        assert!(matches!(
            filter.activate(info.session, "f1", ActivateMode::Primary),
            Ok(Plan::Select { open: true, .. })
        ));
        let session = started(&filter).session;
        filter.load(session);
        assert!(matches!(
            filter.activate(session, "f1", ActivateMode::Alternate),
            Ok(Plan::Select { open: false, .. })
        ));
        // Bad keys never reach Explorer.
        let session = started(&filter).session;
        filter.load(session);
        assert_eq!(
            filter.activate(session, "f99", ActivateMode::Primary),
            Err(Notice::Unavailable)
        );
    }

    #[test]
    fn select_all_selects_every_match_with_the_current_row_focused() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session);
        filter.query(session, 1, "plan").unwrap();
        let plan = filter
            .activate(session, "f3", ActivateMode::SelectAll)
            .unwrap();
        let Plan::Select {
            children,
            open,
            used,
            ..
        } = plan
        else {
            panic!("select plan expected");
        };
        let names: Vec<String> = children
            .iter()
            .map(|pidl| String::from_utf8_lossy(pidl).into_owned())
            .collect();
        assert_eq!(names, vec!["zeta plan.txt", "Plan.docx", "Plans archive"]);
        assert!(!open && used.is_empty());
    }

    #[test]
    fn whole_disk_rows_are_revealed_in_the_tab_or_opened() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session);
        let plan = filter
            .activate(session, "g2", ActivateMode::Primary)
            .unwrap();
        assert_eq!(
            plan,
            Plan::Reveal {
                frame: 77,
                path: PathBuf::from(r"D:\Backup\Plan.docx"),
                is_folder: false
            }
        );
        filter.execute(plan).unwrap();
        let session = started(&filter).session;
        assert_eq!(
            filter.activate(session, "g3", ActivateMode::Alternate),
            Ok(Plan::Open {
                path: PathBuf::from(r"D:\Projects"),
                is_folder: true
            })
        );
        let session = started(&filter).session;
        assert_eq!(
            filter.activate(session, "g404", ActivateMode::Primary),
            Err(Notice::ItemGone)
        );
        let log = filter.backend().entries();
        assert!(log.contains(&r"reveal 77 D:\Backup\Plan.docx".to_string()));
        assert!(log.contains(&r"used D:\Backup\Plan.docx false".to_string()));
    }

    #[test]
    fn elevated_explorer_degrades_loudly_to_whole_disk_results() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        *filter.backend().foreground.lock().unwrap() = Some(explorer(true));
        let info = started(&filter);
        assert_eq!(info.notices, vec![Notice::Elevated]);
        assert!(!info.can_select && !info.loading);
        let loaded = filter.load(info.session).unwrap();
        assert_eq!(loaded.notices, vec![Notice::Elevated]);
        assert!(!filter
            .backend()
            .entries()
            .iter()
            .any(|entry| entry.starts_with("snapshot")));
        let result = filter.query(info.session, 1, "plan").unwrap();
        assert!(result.folder.is_empty());
        assert_eq!(keys(&result.global), vec!["g1", "g2"]);
        // Enter cannot drive an elevated Explorer: the file is opened instead.
        assert!(matches!(
            filter.activate(info.session, "g2", ActivateMode::Primary),
            Ok(Plan::Open { .. })
        ));
    }

    #[test]
    fn unreadable_virtual_and_huge_views_are_reported() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        *filter.backend().snapshot.lock().unwrap() =
            Err(ExplorerError::Worker(WorkerError::Timeout));
        let session = started(&filter).session;
        let info = filter.load(session).unwrap();
        assert_eq!(info.notices, vec![Notice::Timeout]);
        assert!(!info.can_select);
        assert!(filter.query(session, 1, "plan").unwrap().folder.is_empty());
        assert_eq!(
            filter.activate(session, "f0", ActivateMode::Primary),
            Err(Notice::Unavailable)
        );

        let mut virtual_view = view();
        virtual_view.folder_path = None;
        virtual_view.folder_name = "This PC".into();
        virtual_view.truncated = true;
        *filter.backend().snapshot.lock().unwrap() = Ok(virtual_view);
        let session = started(&filter).session;
        let info = filter.load(session).unwrap();
        assert_eq!(info.notices, vec![Notice::VirtualFolder, Notice::Truncated]);
        assert!(
            info.can_select,
            "virtual folders are still selectable by PIDL"
        );

        *filter.backend().snapshot.lock().unwrap() = Err(ExplorerError::AccessDenied);
        let session = started(&filter).session;
        assert_eq!(
            filter.load(session).unwrap().notices,
            vec![Notice::AccessDenied]
        );
    }

    #[test]
    fn failed_selection_is_reported_and_close_hands_back_the_frame() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        let session = started(&filter).session;
        filter.load(session);
        *filter.backend().select_error.lock().unwrap() = Some(ExplorerError::FolderChanged);
        let plan = filter
            .activate(session, "f1", ActivateMode::Primary)
            .unwrap();
        assert_eq!(filter.execute(plan), Err(Notice::FolderChanged.into()));
        assert!(!filter
            .backend()
            .entries()
            .iter()
            .any(|entry| entry.starts_with("used")));

        let session = started(&filter).session;
        assert_eq!(filter.close(session + 1), None);
        assert_eq!(filter.close(session), Some(77));
        assert_eq!(filter.close(session), None);
        assert!(filter.load(session).is_none());
    }

    fn dialog(elevated: bool) -> ForegroundContext {
        ForegroundContext {
            hwnd: 88,
            kind: WindowKind::CommonItemDialog,
            class_name: "#32770".into(),
            exe_name: "notepad.exe".into(),
            uipi_blocked: elevated,
        }
    }

    fn dialog_filter() -> ExplorerFilter<Script> {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        *filter.backend().foreground.lock().unwrap() = Some(dialog(false));
        filter
    }

    fn loaded(filter: &ExplorerFilter<Script>) -> SessionInfo {
        let session = started(filter).session;
        filter.load(session).unwrap()
    }

    fn submits(filter: &ExplorerFilter<Script>) -> Vec<String> {
        filter
            .backend()
            .entries()
            .into_iter()
            .filter(|entry| {
                ["submit", "copy", "used"]
                    .iter()
                    .any(|kind| entry.starts_with(kind))
            })
            .collect()
    }

    #[test]
    fn typed_keys_open_the_popup_for_the_window_the_hook_saw() {
        let filter = ExplorerFilter::new(script(), &IntegrationSettings::default());
        assert!(filter.accepts_typed(&explorer(false)));
        assert!(filter.accepts_typed(&dialog(false)));
        // Elevated targets, other windows and our own are never typed into.
        assert!(!filter.accepts_typed(&explorer(true)));
        assert!(!filter.accepts_typed(&dialog(true)));
        for kind in [WindowKind::Other, WindowKind::Incompatible, WindowKind::Own] {
            assert!(!filter.accepts_typed(&ForegroundContext {
                kind,
                ..explorer(false)
            }));
        }

        let info = match filter.begin(Trigger::Typed { window: 77 }) {
            Begin::Started(info) => info,
            other => panic!("expected a session, got {other:?}"),
        };
        assert_eq!(info.target, TargetKind::Explorer);
        assert_eq!(info.seed, "", "the integration fills the seed in");
        // The foreground changed since the key was typed: no popup (the
        // integration types the key back instead).
        assert_eq!(
            filter.begin(Trigger::Typed { window: 99 }),
            Begin::NotApplicable {
                explorer: true,
                dialog: true
            }
        );
        *filter.backend().foreground.lock().unwrap() = Some(explorer(true));
        assert_eq!(
            filter.begin(Trigger::Typed { window: 77 }),
            Begin::Unsupported
        );

        // Typing serves file dialogs too, even when they have their own chord.
        filter.apply_settings(&IntegrationSettings {
            dialog_filter_hotkey: "Ctrl+Alt+D".into(),
            ..Default::default()
        });
        *filter.backend().foreground.lock().unwrap() = Some(dialog(false));
        assert!(matches!(
            filter.begin(Trigger::Typed { window: 88 }),
            Begin::Started(SessionInfo {
                target: TargetKind::Dialog,
                ..
            })
        ));
        // Each popup's own switch still applies.
        filter.apply_settings(&IntegrationSettings {
            dialog_filter: false,
            ..Default::default()
        });
        assert!(!filter.accepts_typed(&dialog(false)));
        assert_eq!(
            filter.begin(Trigger::Typed { window: 88 }),
            Begin::Unsupported
        );
        filter.apply_settings(&IntegrationSettings {
            explorer_filter: false,
            dialog_filter: false,
            ..Default::default()
        });
        assert_eq!(filter.begin(Trigger::Typed { window: 88 }), Begin::Disabled);
        assert!(!filter.accepts_typed(&explorer(false)));
    }

    #[test]
    fn the_chord_opens_the_same_popup_for_dialogs_by_window_kind() {
        let filter = dialog_filter();
        let info = started(&filter);
        assert_eq!(info.target, TargetKind::Dialog);
        assert!(info.loading && info.can_select && info.notices.is_empty());
        assert_eq!(filter.session_frame(info.session), Some(88));
        assert!(matches!(
            filter.begin(Trigger::Dialog),
            Begin::Started(SessionInfo {
                target: TargetKind::Dialog,
                ..
            })
        ));

        // With its own chord, each chord serves its own target only.
        let own = IntegrationSettings {
            dialog_filter_hotkey: "Ctrl+Alt+D".into(),
            ..Default::default()
        };
        filter.apply_settings(&own);
        assert_eq!(
            filter.begin(Trigger::Popup),
            Begin::NotApplicable {
                explorer: true,
                dialog: false
            }
        );
        *filter.backend().foreground.lock().unwrap() = Some(explorer(false));
        assert_eq!(
            filter.begin(Trigger::Dialog),
            Begin::NotApplicable {
                explorer: false,
                dialog: true
            }
        );

        // Self-drawn toolkit dialogs and our own windows: silent no-op.
        for kind in [WindowKind::Incompatible, WindowKind::Own] {
            *filter.backend().foreground.lock().unwrap() = Some(ForegroundContext {
                kind,
                ..dialog(false)
            });
            assert_eq!(filter.begin(Trigger::Dialog), Begin::Unsupported);
        }

        // M4.2's own switch: an open dialog session ends, the chord is off.
        *filter.backend().foreground.lock().unwrap() = Some(dialog(false));
        filter.apply_settings(&IntegrationSettings::default());
        started(&filter);
        filter.apply_settings(&IntegrationSettings {
            dialog_filter: false,
            ..Default::default()
        });
        assert_eq!(filter.current_session(), None);
        assert!(!filter.is_dialog_enabled() && filter.is_enabled());
        assert_eq!(
            filter.begin(Trigger::Popup),
            Begin::NotApplicable {
                explorer: true,
                dialog: false
            }
        );
        assert_eq!(filter.begin(Trigger::Dialog), Begin::Disabled);
        // Nothing was read from any dialog before `load`.
        assert!(filter.backend().entries().is_empty());
    }

    #[test]
    fn dialog_view_is_resolved_to_real_names_next_to_whole_disk_results() {
        let filter = dialog_filter();
        let info = loaded(&filter);
        assert!(!info.loading && info.can_select && info.notices.is_empty());
        assert_eq!((info.folder_name.as_str(), info.item_count), ("Work", 4));
        assert_eq!(info.folder_path.as_deref(), Some(r"C:\Work"));
        assert_eq!(
            filter.backend().entries(),
            vec![
                "probe 88".to_string(),
                "location 88".to_string(),
                "items 88".to_string(),
                r"disk C:\Work".to_string(),
                r"usage C:\Work".to_string(),
            ]
        );

        // Same engine, same ranking as the Explorer popup.
        let result = filter.query(info.session, 1, "plan").unwrap();
        assert_eq!(keys(&result.folder), vec!["f0", "f2", "f3"]);
        // The hidden extension comes from the disk and is matched and shown.
        assert_eq!(result.folder[0].detail, "Plan.docx");
        assert!(result.folder[1].is_folder);
        assert_eq!(keys(&result.global), vec!["g2"]);
        let docx = filter.query(info.session, 2, "docx").unwrap();
        assert_eq!(keys(&docx.folder), vec!["f0"]);
    }

    #[test]
    fn enter_writes_the_full_path_folders_navigate_and_ctrl_enter_only_writes() {
        let filter = dialog_filter();
        let session = loaded(&filter).session;
        let plan = filter
            .activate(session, "f0", ActivateMode::Primary)
            .unwrap();
        assert_eq!(plan.frame(), Some(88));
        assert!(matches!(
            &plan,
            Plan::Submit { text, mode: SubmitMode::Accept, used: Some(_), .. } if text == r"C:\Work\Plan.docx"
        ));
        filter.execute(plan).unwrap();
        assert_eq!(
            submits(&filter),
            vec![
                r"submit 88 C:\Work\Plan.docx Accept".to_string(),
                r"used C:\Work\Plan.docx false".to_string(),
            ]
        );

        let mode_of = |key: &str, mode: ActivateMode| {
            let session = loaded(&filter).session;
            match filter.activate(session, key, mode) {
                Ok(Plan::Submit { text, mode, .. }) => (text, mode),
                other => panic!("submit plan expected, got {other:?}"),
            }
        };
        assert_eq!(
            mode_of("f2", ActivateMode::Primary),
            (r"C:\Work\Plans archive".into(), SubmitMode::Navigate)
        );
        assert_eq!(
            mode_of("f1", ActivateMode::Alternate),
            (r"C:\Work\notes.txt".into(), SubmitMode::WriteOnly)
        );
        assert_eq!(
            mode_of("f1", ActivateMode::SelectAll),
            (r"C:\Work\notes.txt".into(), SubmitMode::Accept)
        );
        // Whole-disk rows go in with their indexed path.
        assert_eq!(
            mode_of("g3", ActivateMode::Primary),
            (r"D:\Projects".into(), SubmitMode::Navigate)
        );
        assert_eq!(
            mode_of("g2", ActivateMode::Primary),
            (r"D:\Backup\Plan.docx".into(), SubmitMode::Accept)
        );
        let session = loaded(&filter).session;
        assert_eq!(
            filter.activate(session, "f9", ActivateMode::Primary),
            Err(Notice::Unavailable)
        );
    }

    #[test]
    fn failed_submits_fail_open_by_copying_the_path() {
        let filter = dialog_filter();
        for (error, notice) in [
            (DialogError::WriteFailed, Notice::DialogWriteFailed),
            (DialogError::NotNavigated, Notice::DialogWriteFailed),
            (DialogError::Gone, Notice::DialogClosed),
            (
                DialogError::Worker(WorkerError::Timeout),
                Notice::DialogTimeout,
            ),
        ] {
            *filter.backend().submit.lock().unwrap() = Err(error);
            let session = loaded(&filter).session;
            let plan = filter
                .activate(session, "f1", ActivateMode::Primary)
                .unwrap();
            assert_eq!(
                filter.execute(plan),
                Err(Failure {
                    notice,
                    copied: true
                })
            );
        }
        let log = submits(&filter);
        assert!(log.contains(&r"copy C:\Work\notes.txt".to_string()));
        assert!(!log.iter().any(|entry| entry.starts_with("used")));
    }

    #[test]
    fn elevated_dialog_is_never_read_and_enter_copies_with_a_notice() {
        let filter = dialog_filter();
        *filter.backend().foreground.lock().unwrap() = Some(dialog(true));
        let info = started(&filter);
        assert_eq!(info.notices, vec![Notice::DialogElevated]);
        assert!(!info.can_select && !info.loading);
        let loaded = filter.load(info.session).unwrap();
        assert_eq!(loaded.notices, vec![Notice::DialogElevated]);
        assert!(filter.backend().entries().is_empty(), "UIPI: no reads");
        let result = filter.query(info.session, 1, "plan").unwrap();
        assert!(result.folder.is_empty());
        assert_eq!(keys(&result.global), vec!["g1", "g2"]);
        let plan = filter
            .activate(info.session, "g2", ActivateMode::Primary)
            .unwrap();
        assert_eq!(plan.frame(), Some(88));
        assert_eq!(
            filter.execute(plan),
            Err(Failure {
                notice: Notice::DialogElevated,
                copied: true
            })
        );
        assert_eq!(submits(&filter), vec![r"copy D:\Backup\Plan.docx"]);
    }

    #[test]
    fn missing_file_name_box_and_list_degrade_and_the_shape_is_remembered() {
        let filter = dialog_filter();
        // No file-name edit: rows are listed, Enter copies.
        filter
            .backend()
            .probe
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .chosen = None;
        let info = loaded(&filter);
        assert_eq!(info.notices, vec![Notice::NoFileNameBox]);
        assert!(!info.can_select && info.item_count == 4);
        assert!(matches!(
            filter.activate(info.session, "f0", ActivateMode::Primary),
            Ok(Plan::Copy {
                notice: Notice::NoFileNameBox,
                ..
            })
        ));

        // No readable list: the folder is listed from disk (hidden files
        // skipped) and the dialog shape is remembered.
        filter
            .backend()
            .probe
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .chosen = Some("1148".into());
        *filter.backend().items.lock().unwrap() = Err(DialogError::NoItemsView);
        let info = loaded(&filter);
        assert_eq!(info.notices, vec![Notice::ListedFromDisk]);
        assert!(info.can_select);
        assert_eq!(info.item_count, 4);
        assert_eq!(filter.listless_shapes(), 1);
        let calls = |filter: &ExplorerFilter<Script>| {
            filter
                .backend()
                .entries()
                .iter()
                .filter(|entry| entry.starts_with("items"))
                .count()
        };
        let before = calls(&filter);
        loaded(&filter);
        assert_eq!(
            calls(&filter),
            before,
            "known list-less shape is not walked"
        );

        // Neither a list nor a folder: whole-disk rows only, still writable.
        *filter.backend().location.lock().unwrap() = Ok(DialogLocation::default());
        let info = loaded(&filter);
        assert_eq!(info.notices, vec![Notice::DialogUnavailable]);
        assert!(info.can_select && info.item_count == 0);

        // A hung dialog: the bounded read times out and says so.
        let filter = dialog_filter();
        *filter.backend().items.lock().unwrap() = Err(DialogError::Worker(WorkerError::Timeout));
        *filter.backend().disk.lock().unwrap() = None;
        assert_eq!(loaded(&filter).notices, vec![Notice::DialogTimeout]);
        assert_eq!(filter.listless_shapes(), 0);
    }

    #[test]
    fn items_without_a_folder_path_are_written_by_name() {
        let filter = dialog_filter();
        // Pre-Vista layout: no address bar, only the "Look in" name.
        *filter.backend().location.lock().unwrap() = Ok(DialogLocation {
            folder: None,
            label: "Work".into(),
        });
        filter
            .backend()
            .items
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .items
            .push(ListedItem {
                name: "Local Disk (C:)".into(),
                value: String::new(),
            });
        let info = loaded(&filter);
        assert_eq!(info.notices, vec![Notice::NoFolderPath]);
        assert_eq!(info.folder_path, None);
        assert!(!filter
            .backend()
            .entries()
            .iter()
            .any(|entry| entry.starts_with("disk")));
        let plan = filter
            .activate(info.session, "f0", ActivateMode::Primary)
            .unwrap();
        assert!(matches!(
            plan,
            Plan::Submit { ref text, mode: SubmitMode::Accept, used: None, .. } if text == "Plan"
        ));
        let session = loaded(&filter).session;
        assert!(matches!(
            filter.activate(session, "f4", ActivateMode::Primary),
            Ok(Plan::Submit { ref text, mode: SubmitMode::Navigate, .. }) if text == r"C:\"
        ));
    }
}
