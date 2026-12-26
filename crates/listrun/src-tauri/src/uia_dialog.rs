//! File-dialog control: capability probe, path write and navigation.
//!
//! One strategy serves legacy `#32770` and Vista+ CommonItemDialog dialogs:
//! find the file-name Edit (compat anchors → AutomationId, falling back to the
//! first enabled Edit), type the folder path into it, submit **once** (Enter,
//! or `WM_COMMAND IDOK` where a compat rule asks for it), confirm that the
//! dialog actually navigated, then put the user's original file name back.
//!
//! Safety rules learned from real dialogs (see `tests/dialog_fixture.rs`):
//! * Vista+ dialogs keep an internal file-name model that follows typed input
//!   only. `WM_SETTEXT` / `ValuePattern.SetValue` change the visible text but
//!   a submit then acts on the *old* name (it saved `keep-me.txt` in the
//!   fixture). The default write therefore posts characters to the edit, and
//!   write methods are never chained into a less safe fallback.
//! * Exactly one submit is sent, success is only reported once navigation is
//!   observed, and a dialog that closes instead is reported as such.
//! * The original file name is restored only after the navigation wait, so a
//!   still-pending submit can never pick up the restored name.
//!
//! Every cross-process call is bounded to 300 ms (UIA connection/transaction
//! timeouts, `SendMessageTimeout`); the whole operation runs on a dedicated
//! STA worker with its own hard deadline. The dialog's current folder (for the
//! reverse switch) is read from the address breadcrumb toolbar — `IFileDialog`
//! itself is only reachable in-process.
//!
//! M4.2 adds read access for the filter popup ([`DialogReader`]): the items of
//! the dialog's current view are enumerated through UIA — the list under the
//! dialog's `SHELLDLL_DefView` (DirectUI items view or legacy
//! `SysListView32`), one `FindAllBuildCache` round trip with Name / Value /
//! ControlType batched in a `CacheRequest` — on its own STA worker whose every
//! call has a hard 300 ms deadline, so a hung dialog can only cost the popup
//! its folder section. The dialog's list is never modified (design §1): the
//! popup filters its own copy, and a pick is submitted through
//! [`DialogService::submit_path`], the M4.0 write-and-Enter path.

use crate::compat::{Rule, SubmitMethod, WriteMethod};
use crate::shell_explorer::FolderItem;
use crate::sta_worker::{StaWorker, WorkerError, CROSS_PROCESS_TIMEOUT};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long we wait for evidence that the dialog navigated.
pub const NAVIGATION_WAIT: Duration = Duration::from_millis(800);

/// Whole-operation deadline: probe + write + submit + confirm + restore, each
/// cross-process step of which is individually bounded to 300 ms.
pub const DIALOG_OPERATION_TIMEOUT: Duration = Duration::from_millis(1800);

/// Hard deadline of every M4.2 read (probe, location, item enumeration).
pub const DIALOG_READ_TIMEOUT: Duration = CROSS_PROCESS_TIMEOUT;

/// Share of [`DIALOG_READ_TIMEOUT`] the item enumeration may spend before it
/// stops expanding groups and reports a truncated list instead of timing out.
pub const ITEMS_BUDGET: Duration = Duration::from_millis(220);

/// Most items taken from a dialog view (matches the M4.1 snapshot scale).
pub const MAX_DIALOG_ITEMS: usize = 5_000;

/// Most entries read from the dialog's folder on disk.
pub const MAX_DISK_ENTRIES: usize = 20_000;

/// Deadline of the in-process directory listing (network shares can stall).
pub const DISK_LISTING_TIMEOUT: Duration = Duration::from_millis(1_000);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DialogError {
    #[error("dialog window is gone")]
    Gone,
    #[error("no usable file-name edit was found")]
    NoEdit,
    #[error("dialog did not accept the path")]
    WriteFailed,
    #[error("dialog did not respond to submit")]
    SubmitFailed,
    #[error("dialog did not navigate to the folder")]
    NotNavigated,
    #[error("dialog closed instead of navigating")]
    Closed,
    #[error("dialog location is not a file-system folder")]
    NoFolder,
    #[error("dialog exposes no readable items view")]
    NoItemsView,
    #[error(transparent)]
    Worker(#[from] WorkerError),
}

/// One Edit control found under the dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct EditCandidate {
    pub automation_id: String,
    pub hwnd: isize,
    pub enabled: bool,
    pub offscreen: bool,
}

impl EditCandidate {
    fn usable(&self, any_visible: bool) -> bool {
        // A dialog that is still initialising (or hosted headless) reports every
        // control as hidden; then visibility cannot discriminate and is ignored.
        self.enabled && self.hwnd != 0 && (!self.offscreen || !any_visible)
    }
}

/// Chooses the file-name edit: first usable anchor match in anchor order,
/// otherwise the first usable Edit.
pub fn choose_edit(candidates: &[EditCandidate], anchors: &[String]) -> Option<usize> {
    let any_visible = candidates.iter().any(|candidate| !candidate.offscreen);
    anchors
        .iter()
        .find_map(|anchor| {
            candidates.iter().position(|candidate| {
                candidate.usable(any_visible) && &candidate.automation_id == anchor
            })
        })
        .or_else(|| {
            candidates
                .iter()
                .position(|candidate| candidate.usable(any_visible))
        })
}

/// Extracts a folder from breadcrumb text such as `Address: C:\Users` or
/// `地址: D:\工作`, independent of the UI language. Drive roots may appear as
/// `Local Disk (C:)`. Virtual locations (This PC, Libraries) yield `None`.
pub fn parse_address_text(text: &str) -> Option<PathBuf> {
    let chars: Vec<char> = text.chars().collect();
    for index in 0..chars.len() {
        let rest: String = chars[index..].iter().collect();
        if rest.starts_with(r"\\") && rest.len() > 2 {
            return Some(PathBuf::from(rest.trim_end()));
        }
        if chars[index].is_ascii_alphabetic()
            && chars.get(index + 1) == Some(&':')
            && chars.get(index + 2) == Some(&'\\')
            && (index == 0 || !chars[index - 1].is_ascii_alphanumeric())
        {
            return Some(PathBuf::from(rest.trim_end()));
        }
    }
    // "Local Disk (C:)" style drive roots.
    let open = text.rfind('(')?;
    let inner = text[open + 1..].strip_suffix(')')?;
    let bytes = inner.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(PathBuf::from(format!("{inner}\\")));
    }
    None
}

/// Case-insensitive folder comparison that ignores trailing separators.
pub fn same_folder(left: &Path, right: &Path) -> bool {
    let normalize = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    normalize(left) == normalize(right)
}

/// Probe cache key: exe + window class + the dialog's Edit AutomationId set.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProbeKey {
    pub exe: String,
    pub class: String,
    pub automation_ids: Vec<String>,
}

impl ProbeKey {
    pub fn new(exe: &str, class: &str, candidates: &[EditCandidate]) -> Self {
        let mut automation_ids: Vec<String> = candidates
            .iter()
            .map(|candidate| candidate.automation_id.clone())
            .collect();
        automation_ids.sort();
        automation_ids.dedup();
        Self {
            exe: exe.to_owned(),
            class: class.to_owned(),
            automation_ids,
        }
    }
}

/// What worked last time for a dialog shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    pub automation_id: String,
}

/// Remembers per-shape capabilities; failures evict so a later attempt re-probes.
#[derive(Debug, Default)]
pub struct ProbeCache {
    entries: HashMap<ProbeKey, Capability>,
}

impl ProbeCache {
    pub fn get(&self, key: &ProbeKey) -> Option<&Capability> {
        self.entries.get(key)
    }

    pub fn record_success(&mut self, key: ProbeKey, capability: Capability) {
        self.entries.insert(key, capability);
    }

    pub fn record_failure(&mut self, key: &ProbeKey) {
        self.entries.remove(key);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Evidence gathered while waiting after a submit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub dialog_alive: bool,
    /// Folder shown by the breadcrumb, when the dialog has one.
    pub breadcrumb: Option<PathBuf>,
    pub has_breadcrumb: bool,
    /// Current file-name edit text, if readable.
    pub edit_text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Navigated,
    Closed,
    Pending,
}

/// Decides whether a dialog navigated to `folder` after we submitted
/// `written`. Breadcrumb dialogs must show the folder; legacy dialogs (no
/// breadcrumb) prove it by consuming the path from the edit.
pub fn judge_navigation(observation: &Observation, folder: &Path, written: &str) -> Verdict {
    if !observation.dialog_alive {
        return Verdict::Closed;
    }
    if observation.has_breadcrumb {
        return match &observation.breadcrumb {
            Some(shown) if same_folder(shown, folder) => Verdict::Navigated,
            _ => Verdict::Pending,
        };
    }
    match &observation.edit_text {
        Some(text) if text != written => Verdict::Navigated,
        None => Verdict::Navigated,
        _ => Verdict::Pending,
    }
}

/// One entry of the dialog's items view, as UIA reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListedItem {
    /// What the dialog shows (the extension may be hidden, the name localized).
    pub name: String,
    /// UIA Value when the list exposes one; some lists report a full path.
    pub value: String,
}

/// The dialog's current view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DialogItems {
    pub items: Vec<ListedItem>,
    /// The item cap or the time budget was reached.
    pub truncated: bool,
}

/// Where the dialog is, as far as its own UI tells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DialogLocation {
    /// File-system folder; `None` for virtual locations and for dialogs
    /// without an address breadcrumb (pre-Vista layout).
    pub folder: Option<PathBuf>,
    /// Name to show for the location ("Downloads", "This PC", "Look in" text).
    pub label: String,
}

/// A directory entry read in our own process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskEntry {
    pub name: String,
    pub is_dir: bool,
    /// Hidden or system: dialogs with default settings do not show it.
    pub hidden: bool,
}

fn is_absolute_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    (text.starts_with(r"\\") && text.len() > 2)
        || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == br":\")
}

fn file_stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

/// Label for a location: the breadcrumb text without its localized
/// "Address:" prefix, or the folder's own name.
pub fn location_label(breadcrumb: &str, folder: Option<&Path>) -> String {
    if let Some(name) = folder.and_then(Path::file_name) {
        return name.to_string_lossy().into_owned();
    }
    if let Some(folder) = folder {
        return folder.to_string_lossy().into_owned();
    }
    let text = breadcrumb.trim();
    text.split_once(": ")
        .or_else(|| text.split_once('：'))
        .map_or(text, |(_, rest)| rest.trim())
        .to_owned()
}

/// Resolves the dialog's items against its folder read from disk: the real
/// file name (dialogs may hide known extensions, pitfall #9), the folder flag
/// and the full path. Each disk entry is used at most once, so two items both
/// shown as "Report" become `Report.docx` and `Report.pdf`, and each popup row
/// carries its real name. Items without a match (localized or virtual names)
/// keep no path; a drive shown as `Local Disk (C:)` resolves to its root.
pub fn resolve_items(
    listed: &[ListedItem],
    folder: Option<&Path>,
    disk: &[DiskEntry],
) -> Vec<FolderItem> {
    let mut order: Vec<usize> = (0..disk.len()).collect();
    order.sort_by_cached_key(|index| disk[*index].name.to_lowercase());
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_stem: HashMap<String, Vec<usize>> = HashMap::new();
    for index in order {
        let entry = &disk[index];
        by_name
            .entry(entry.name.to_lowercase())
            .or_default()
            .push(index);
        if !entry.is_dir {
            by_stem
                .entry(file_stem(&entry.name).to_lowercase())
                .or_default()
                .push(index);
        }
    }
    let mut used: HashSet<usize> = HashSet::new();
    let mut claim = |candidates: Option<&Vec<usize>>| -> Option<usize> {
        let index = candidates?
            .iter()
            .copied()
            .find(|index| !used.contains(index))?;
        used.insert(index);
        Some(index)
    };
    listed
        .iter()
        .map(|item| {
            let name = item.name.trim();
            if is_absolute_path(&item.value) {
                let path = Path::new(&item.value);
                let file_name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| item.value.clone());
                let entry = claim(by_name.get(&file_name.to_lowercase())).map(|i| &disk[i]);
                return FolderItem {
                    pidl: Vec::new(),
                    display_name: name.to_owned(),
                    file_name,
                    path: Some(item.value.clone()),
                    is_folder: entry.is_some_and(|entry| entry.is_dir),
                };
            }
            let lower = name.to_lowercase();
            let entry = claim(by_name.get(&lower))
                .or_else(|| claim(by_stem.get(&lower)))
                .map(|index| &disk[index]);
            match (entry, folder) {
                (Some(entry), Some(folder)) => FolderItem {
                    pidl: Vec::new(),
                    display_name: name.to_owned(),
                    file_name: entry.name.clone(),
                    path: Some(folder.join(&entry.name).to_string_lossy().into_owned()),
                    is_folder: entry.is_dir,
                },
                _ => {
                    let drive = parse_address_text(name).filter(|_| folder.is_none());
                    FolderItem {
                        pidl: Vec::new(),
                        display_name: name.to_owned(),
                        file_name: name.to_owned(),
                        is_folder: drive.is_some(),
                        path: drive.map(|root| root.to_string_lossy().into_owned()),
                    }
                }
            }
        })
        .collect()
}

/// The folder listed from disk when the dialog's own view cannot be read:
/// visible entries, folders first, then by name (the dialogs' default order).
pub fn disk_items(folder: &Path, disk: &[DiskEntry]) -> Vec<FolderItem> {
    let mut entries: Vec<&DiskEntry> = disk.iter().filter(|entry| !entry.hidden).collect();
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    entries
        .into_iter()
        .map(|entry| FolderItem {
            pidl: Vec::new(),
            display_name: entry.name.clone(),
            file_name: entry.name.clone(),
            path: Some(folder.join(&entry.name).to_string_lossy().into_owned()),
            is_folder: entry.is_dir,
        })
        .collect()
}

/// Lists `folder` in our own process (at most `limit` entries; `true` when
/// cut short). Only cheap directory-entry data is read — no file is opened,
/// so cloud placeholders are never hydrated (pitfall #8).
pub fn read_folder(folder: &Path, limit: usize) -> std::io::Result<(Vec<DiskEntry>, bool)> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        if entries.len() >= limit {
            return Ok((entries, true));
        }
        let Ok(entry) = entry else { continue };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let (is_dir, hidden) = entry_flags(&metadata);
        entries.push(DiskEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir,
            hidden,
        });
    }
    Ok((entries, false))
}

#[cfg(windows)]
fn entry_flags(metadata: &std::fs::Metadata) -> (bool, bool) {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const DIRECTORY: u32 = 0x10;
    let attributes = metadata.file_attributes();
    // Junctions and directory symlinks carry the directory attribute too.
    (
        attributes & DIRECTORY != 0,
        attributes & (HIDDEN | SYSTEM) != 0,
    )
}

#[cfg(not(windows))]
fn entry_flags(metadata: &std::fs::Metadata) -> (bool, bool) {
    (metadata.is_dir(), false)
}

/// How a picked path is handed to the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitMode {
    /// A folder: navigate there, confirm it, then restore the file name
    /// (exactly the M4.0 quick switch).
    Navigate,
    /// A file or a bare name: write it and press Enter once; the dialog
    /// decides (open, ask to overwrite, report an error...).
    Accept,
    /// Only write it; the user reviews it and presses Enter.
    WriteOnly,
}

/// What the dialog did with a submitted path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submitted {
    /// The dialog shows the folder now.
    Navigated,
    /// The dialog accepted the file and closed.
    Accepted,
    /// The text is in the file-name box and the dialog is still open
    /// (write-only, or the dialog asks something first).
    Written,
}

/// Everything a dialog operation needs, as plain `Send` data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogTarget {
    pub hwnd: isize,
    pub exe: String,
    pub class: String,
    pub rule: Rule,
}

/// Capability probe result (no side effects on the dialog).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProbeReport {
    pub edits: Vec<EditCandidate>,
    pub chosen: Option<String>,
    pub uia_available: bool,
    pub has_breadcrumb: bool,
}

/// Outcome details of a successful navigation (for diagnostics/tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigateReport {
    pub automation_id: String,
    pub write: WriteMethod,
    pub submit: SubmitMethod,
    pub restored_file_name: bool,
}

/// Dialog automation service; owns its STA thread and probe cache.
pub struct DialogService {
    worker: StaWorker,
    cache: Arc<Mutex<ProbeCache>>,
}

impl Default for DialogService {
    fn default() -> Self {
        Self {
            worker: StaWorker::new("uia-dialog", DIALOG_OPERATION_TIMEOUT),
            cache: Arc::new(Mutex::new(ProbeCache::default())),
        }
    }
}

impl DialogService {
    /// Finds the file-name edit without touching the dialog.
    pub fn probe(&self, target: DialogTarget) -> Result<ProbeReport, DialogError> {
        self.worker.call(move || platform::probe(&target))?
    }

    /// Navigates the dialog to `folder` by writing it into the file-name edit.
    pub fn navigate(
        &self,
        target: DialogTarget,
        folder: &Path,
    ) -> Result<NavigateReport, DialogError> {
        let folder = folder.to_path_buf();
        let cache = Arc::clone(&self.cache);
        self.worker
            .call(move || platform::navigate(&target, &folder, &cache))?
    }

    /// Reads the folder currently shown by the dialog.
    pub fn current_folder(&self, hwnd: isize) -> Result<PathBuf, DialogError> {
        self.worker.call(move || platform::current_folder(hwnd))?
    }

    /// M4.2 submit: writes `text` (a full path, or a bare item name when the
    /// dialog's folder is unknown) into the file-name edit and, unless
    /// `WriteOnly`, presses Enter once. Folders are confirmed like a quick
    /// switch; files are the dialog's to accept.
    pub fn submit_path(
        &self,
        target: DialogTarget,
        text: String,
        mode: SubmitMode,
    ) -> Result<Submitted, DialogError> {
        let cache = Arc::clone(&self.cache);
        self.worker.call(move || match mode {
            SubmitMode::Navigate => {
                platform::navigate(&target, Path::new(&text), &cache).map(|_| Submitted::Navigated)
            }
            SubmitMode::Accept | SubmitMode::WriteOnly => {
                platform::write_and_submit(&target, &text, mode == SubmitMode::Accept, &cache)
            }
        })?
    }

    pub fn cached_shapes(&self) -> usize {
        self.cache.lock().map(|cache| cache.len()).unwrap_or(0)
    }
}

/// Read-only access to a file dialog for the M4.2 popup. Every call is one
/// job on the `uia-dialog-items` STA worker with the hard 300 ms deadline
/// ([`DIALOG_READ_TIMEOUT`]); the in-process folder listing has its own
/// worker, so a slow share cannot delay the next dialog read.
pub struct DialogReader {
    worker: StaWorker,
    disk: StaWorker,
}

impl Default for DialogReader {
    fn default() -> Self {
        Self {
            worker: StaWorker::new("uia-dialog-items", DIALOG_READ_TIMEOUT),
            disk: StaWorker::new("dialog-folder-disk", DISK_LISTING_TIMEOUT),
        }
    }
}

impl DialogReader {
    /// Capability probe: finds the file-name edit without touching it.
    pub fn probe(&self, target: DialogTarget) -> Result<ProbeReport, DialogError> {
        self.worker.call(move || platform::probe(&target))?
    }

    /// The dialog's folder (breadcrumb) and a label for it.
    pub fn location(&self, hwnd: isize) -> Result<DialogLocation, DialogError> {
        self.worker.call(move || platform::location(hwnd))?
    }

    /// Items of the dialog's current view (names as shown).
    pub fn items(&self, hwnd: isize) -> Result<DialogItems, DialogError> {
        self.worker
            .call(move || platform::list_items(hwnd, ITEMS_BUDGET))?
    }

    /// `folder` listed in our process; `None` when unreadable or too slow.
    pub fn read_folder(&self, folder: &Path) -> Option<(Vec<DiskEntry>, bool)> {
        let folder = folder.to_path_buf();
        self.disk
            .call(move || read_folder(&folder, MAX_DISK_ENTRIES).ok())
            .ok()
            .flatten()
    }
}

/// Reads the focused UI element's screen rectangle (M4.1 popup anchor) on its
/// own STA worker with the 300 ms cross-process deadline.
pub struct FocusProbe {
    worker: StaWorker,
}

impl Default for FocusProbe {
    fn default() -> Self {
        Self {
            worker: StaWorker::new("uia-focus", crate::sta_worker::CROSS_PROCESS_TIMEOUT),
        }
    }
}

impl FocusProbe {
    /// `(left, top, right, bottom)` of the focused element when it belongs
    /// to process `pid`; `None` on timeout or for any other process.
    pub fn focused_rect(&self, pid: u32) -> Option<(i32, i32, i32, i32)> {
        if pid == 0 {
            return None;
        }
        self.worker
            .call(move || platform::focused_rect(pid))
            .ok()
            .flatten()
    }

    /// UIA control type of the focused element when it belongs to process
    /// `pid` (M4.3 gate: Edit / Document focus blocks type-to-filter).
    pub fn focused_control_type(&self, pid: u32) -> Option<i32> {
        if pid == 0 {
            return None;
        }
        self.worker
            .call(move || platform::focused_control_type(pid))
            .ok()
            .flatten()
    }
}

#[cfg(windows)]
mod platform {
    use super::{
        choose_edit, judge_navigation, location_label, parse_address_text, Capability, DialogError,
        DialogItems, DialogLocation, DialogTarget, EditCandidate, ListedItem, NavigateReport,
        Observation, ProbeCache, ProbeKey, ProbeReport, Submitted, Verdict, MAX_DIALOG_ITEMS,
        NAVIGATION_WAIT,
    };
    use crate::compat::{SubmitMethod, WriteMethod};
    use crate::sta_worker::CROSS_PROCESS_TIMEOUT;
    use crate::win_context::win32;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::core::{Interface, BSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
        IUIAutomationCondition, IUIAutomationElement, IUIAutomationSelectionItemPattern,
        IUIAutomationValuePattern, TreeScope_Children, TreeScope_Descendants,
        UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_DataGridControlTypeId,
        UIA_DataItemControlTypeId, UIA_EditControlTypeId, UIA_GroupControlTypeId,
        UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_ListControlTypeId,
        UIA_ListItemControlTypeId, UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId,
        UIA_SelectionItemPatternId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
        UIA_CONTROLTYPE_ID,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_RETURN};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetParent, PostMessageW, SendMessageTimeoutW, BN_CLICKED, IDOK, SMTO_ABORTIFHUNG,
        SMTO_BLOCK, WM_CHAR, WM_COMMAND, WM_GETTEXT, WM_GETTEXTLENGTH, WM_KEYDOWN, WM_KEYUP,
        WM_SETTEXT,
    };

    /// `EM_SETSEL` (winuser.h); defined here to avoid the whole Controls feature.
    const EM_SETSEL: u32 = 0x00B1;

    const TIMEOUT_MS: u32 = CROSS_PROCESS_TIMEOUT.as_millis() as u32;

    fn send(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<usize> {
        let mut result = 0usize;
        // SAFETY: bounded, hang-aware send; pointers in lparam are owned by the caller.
        let ok = unsafe {
            SendMessageTimeoutW(
                window,
                message,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                TIMEOUT_MS,
                Some(&mut result),
            )
        };
        (ok.0 != 0).then_some(result)
    }

    fn get_text(window: HWND) -> Option<String> {
        let length = send(window, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0))?;
        let mut buffer = vec![0u16; length.min(32 * 1024) + 1];
        let copied = send(
            window,
            WM_GETTEXT,
            WPARAM(buffer.len()),
            LPARAM(buffer.as_mut_ptr() as isize),
        )?;
        Some(String::from_utf16_lossy(
            &buffer[..copied.min(buffer.len())],
        ))
    }

    fn set_text(window: HWND, text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        send(
            window,
            WM_SETTEXT,
            WPARAM(0),
            LPARAM(wide.as_ptr() as isize),
        )
        .is_some_and(|ok| ok != 0)
    }

    fn automation() -> Option<IUIAutomation> {
        // SAFETY: created and used on this STA worker thread only.
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(bounded) = automation.cast::<IUIAutomation2>() {
                let _ = bounded.SetConnectionTimeout(TIMEOUT_MS);
                let _ = bounded.SetTransactionTimeout(TIMEOUT_MS);
            }
            Some(automation)
        }
    }

    /// UIA probe for windowless edits: all Edit descendants with the
    /// properties we need, fetched in one round trip through a CacheRequest.
    fn uia_edits(
        automation: &IUIAutomation,
        dialog: HWND,
    ) -> Option<Vec<(EditCandidate, IUIAutomationElement)>> {
        // SAFETY: COM calls on this STA thread; errors propagate as None.
        unsafe {
            let root = automation.ElementFromHandle(dialog).ok()?;
            let condition = automation
                .CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_EditControlTypeId.0),
                )
                .ok()?;
            let cache = automation.CreateCacheRequest().ok()?;
            for property in [
                UIA_AutomationIdPropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_NativeWindowHandlePropertyId,
            ] {
                cache.AddProperty(property).ok()?;
            }
            let found = root
                .FindAllBuildCache(TreeScope_Descendants, &condition, &cache)
                .ok()?;
            let mut edits = Vec::new();
            for index in 0..found.Length().ok()? {
                let Ok(element) = found.GetElement(index) else {
                    continue;
                };
                let candidate = EditCandidate {
                    automation_id: element
                        .CachedAutomationId()
                        .map(|id| id.to_string())
                        .unwrap_or_default(),
                    hwnd: element
                        .CachedNativeWindowHandle()
                        .map(win32::raw)
                        .unwrap_or(0),
                    enabled: element.CachedIsEnabled().is_ok_and(|value| value.as_bool()),
                    offscreen: element
                        .CachedIsOffscreen()
                        .is_ok_and(|value| value.as_bool()),
                };
                edits.push((candidate, element));
            }
            Some(edits)
        }
    }

    /// Win32 probe: Edit descendants keyed like UIA AutomationIds. An edit
    /// hosted by a ComboBox carries the generic id 1001, so the combo's id wins
    /// when it has one (legacy `cmb13` = 1148); a zero-id combo (Vista+ save
    /// dialog) leaves the edit's own id.
    fn win32_edits(dialog: HWND) -> Vec<EditCandidate> {
        win32::descendants(dialog)
            .into_iter()
            .filter(|child| win32::class_name(*child).eq_ignore_ascii_case("Edit"))
            .map(|child| {
                let mut id = win32::control_id(child);
                // SAFETY: GetParent tolerates any handle.
                if let Ok(parent) = unsafe { GetParent(child) } {
                    let parent_id = win32::control_id(parent);
                    if parent_id != 0 && win32::class_name(parent).starts_with("ComboBox") {
                        id = parent_id;
                    }
                }
                EditCandidate {
                    automation_id: id.to_string(),
                    hwnd: win32::raw(child),
                    enabled: win32::is_enabled(child),
                    offscreen: !win32::is_visible(child),
                }
            })
            .collect()
    }

    fn breadcrumb(dialog: HWND) -> Option<HWND> {
        win32::descendants(dialog).into_iter().find(|child| {
            win32::class_name(*child) == "ToolbarWindow32"
                // SAFETY: GetParent tolerates any handle.
                && unsafe { GetParent(*child) }
                    .is_ok_and(|parent| win32::class_name(parent) == "Breadcrumb Parent")
        })
    }

    fn breadcrumb_folder(toolbar: HWND) -> Option<PathBuf> {
        get_text(toolbar).as_deref().and_then(parse_address_text)
    }

    fn read_value(element: Option<&IUIAutomationElement>, edit: HWND) -> Option<String> {
        if let Some(element) = element {
            // SAFETY: COM call on this STA thread.
            let value = unsafe {
                element
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|pattern| pattern.CurrentValue())
            };
            if let Ok(value) = value {
                return Some(value.to_string());
            }
        }
        get_text(edit)
    }

    fn write_value(
        method: WriteMethod,
        element: Option<&IUIAutomationElement>,
        edit: HWND,
        text: &str,
    ) -> bool {
        match method {
            WriteMethod::Type => type_text(element, edit, text),
            WriteMethod::UiaValue => {
                element.is_some_and(|element| {
                    // SAFETY: COM call on this STA thread.
                    unsafe {
                        element
                            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                            .and_then(|pattern| pattern.SetValue(&BSTR::from(text)))
                            .is_ok()
                    }
                }) && read_value(element, edit).is_none_or(|value| value == text)
            }
            WriteMethod::WmSettext => {
                set_text(edit, text) && read_value(element, edit).is_none_or(|value| value == text)
            }
        }
    }

    /// Replaces the edit's text through its input path: select all, then post
    /// the characters (or a Backspace to clear). Unlike WM_SETTEXT this is what
    /// the Vista+ dialog's file-name model listens to. Messages go straight to
    /// the target edit; nothing is hooked or intercepted.
    fn type_text(element: Option<&IUIAutomationElement>, edit: HWND, text: &str) -> bool {
        if send(edit, EM_SETSEL, WPARAM(0), LPARAM(-1)).is_none() {
            return false;
        }
        let units: Vec<u16> = if text.is_empty() {
            vec![VK_BACK.0]
        } else {
            text.encode_utf16().collect()
        };
        for unit in units {
            // SAFETY: posting plain character messages to a live window.
            if unsafe { PostMessageW(Some(edit), WM_CHAR, WPARAM(unit as usize), LPARAM(1)) }
                .is_err()
            {
                return false;
            }
        }
        let deadline = Instant::now() + CROSS_PROCESS_TIMEOUT;
        loop {
            if read_value(element, edit).as_deref() == Some(text) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn submit(method: SubmitMethod, dialog: HWND, edit: HWND) -> bool {
        match method {
            SubmitMethod::Idok => {
                let wparam = WPARAM(((BN_CLICKED as usize) << 16) | IDOK.0 as usize);
                send(dialog, WM_COMMAND, wparam, LPARAM(0)).is_some()
            }
            SubmitMethod::Enter => {
                let key = WPARAM(VK_RETURN.0 as usize);
                // SAFETY: posting a key pair to the focused file-name edit, as
                // if the user pressed Enter there; nothing is intercepted.
                unsafe {
                    PostMessageW(Some(edit), WM_KEYDOWN, key, LPARAM(0x001C_0001)).is_ok()
                        && PostMessageW(Some(edit), WM_KEYUP, key, LPARAM(0xC01C_0001u32 as isize))
                            .is_ok()
                }
            }
        }
    }

    struct Probed {
        candidates: Vec<EditCandidate>,
        chosen: Option<usize>,
        element: Option<IUIAutomationElement>,
        uia_available: bool,
        key: ProbeKey,
    }

    fn probe_dialog(target: &DialogTarget, cache: Option<&Mutex<ProbeCache>>) -> Probed {
        let dialog = win32::hwnd(target.hwnd);
        let automation = automation();
        // Message-free Win32 enumeration first; the UIA descendant search
        // (which would walk the whole shell view) only for windowless edits.
        let mut candidates = win32_edits(dialog);
        let mut uia = Vec::new();
        if candidates.is_empty() {
            uia = automation
                .as_ref()
                .and_then(|automation| uia_edits(automation, dialog))
                .unwrap_or_default();
            candidates = uia.iter().map(|(candidate, _)| candidate.clone()).collect();
        }
        let key = ProbeKey::new(&target.exe, &target.class, &candidates);
        let cached = cache
            .and_then(|cache| cache.lock().ok())
            .and_then(|cache| cache.get(&key).cloned());
        let mut anchors: Vec<String> = cached
            .iter()
            .map(|capability| capability.automation_id.clone())
            .collect();
        anchors.extend(target.rule.anchors.iter().cloned());
        let chosen = choose_edit(&candidates, &anchors);
        let element = chosen.and_then(|index| {
            if uia.is_empty() {
                let edit = win32::hwnd(candidates[index].hwnd);
                automation.as_ref().and_then(|automation| {
                    // SAFETY: COM call on this STA thread; targets one known HWND.
                    unsafe { automation.ElementFromHandle(edit) }.ok()
                })
            } else {
                Some(uia.swap_remove(index).1)
            }
        });
        Probed {
            candidates,
            chosen,
            element,
            uia_available: automation.is_some(),
            key,
        }
    }

    pub fn probe(target: &DialogTarget) -> Result<ProbeReport, DialogError> {
        if !win32::is_window(target.hwnd) {
            return Err(DialogError::Gone);
        }
        let probed = probe_dialog(target, None);
        Ok(ProbeReport {
            chosen: probed
                .chosen
                .map(|index| probed.candidates[index].automation_id.clone()),
            edits: probed.candidates,
            uia_available: probed.uia_available,
            has_breadcrumb: breadcrumb(win32::hwnd(target.hwnd)).is_some(),
        })
    }

    fn observe(
        dialog: isize,
        toolbar: Option<HWND>,
        element: Option<&IUIAutomationElement>,
        edit: HWND,
    ) -> Observation {
        let dialog_alive = win32::is_window(dialog);
        Observation {
            dialog_alive,
            has_breadcrumb: toolbar.is_some(),
            breadcrumb: toolbar.filter(|_| dialog_alive).and_then(breadcrumb_folder),
            edit_text: dialog_alive.then(|| read_value(element, edit)).flatten(),
        }
    }

    pub fn navigate(
        target: &DialogTarget,
        folder: &Path,
        cache: &Mutex<ProbeCache>,
    ) -> Result<NavigateReport, DialogError> {
        if !win32::is_window(target.hwnd) {
            return Err(DialogError::Gone);
        }
        let dialog = win32::hwnd(target.hwnd);
        let probed = probe_dialog(target, Some(cache));
        let record_failure = |key: &ProbeKey| {
            if let Ok(mut cache) = cache.lock() {
                cache.record_failure(key);
            }
        };
        let index = probed.chosen.ok_or(DialogError::NoEdit)?;
        let chosen = probed.candidates[index].clone();
        let element = probed.element.as_ref();
        let edit = win32::hwnd(chosen.hwnd);
        let toolbar = breadcrumb(dialog);
        let text = folder.to_string_lossy().into_owned();
        let original = read_value(element, edit).unwrap_or_default();

        // One write method only: falling back from typing to WM_SETTEXT would
        // leave the dialog's model on the old name (see module docs).
        let write = target.rule.write;
        if !write_value(write, element, edit, &text) {
            // Fail-open: undo a partially typed path.
            let _ = write_value(write, element, edit, &original);
            record_failure(&probed.key);
            return Err(DialogError::WriteFailed);
        }

        // Exactly one submit: chaining methods could act on a stale name twice.
        let submit_method = target.rule.submit;
        let mut verdict = if submit(submit_method, dialog, edit) {
            Verdict::Pending
        } else {
            Verdict::Closed
        };
        let submitted = verdict == Verdict::Pending;
        let deadline = Instant::now() + NAVIGATION_WAIT;
        while submitted && verdict == Verdict::Pending && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
            verdict =
                judge_navigation(&observe(target.hwnd, toolbar, element, edit), folder, &text);
        }

        // Fail-open: once the wait is over, put the user's file name back so
        // our text never lingers. Without navigation it is restored even when
        // the rule opts out of restoring.
        let restored = (target.rule.restore_file_name || verdict != Verdict::Navigated)
            && win32::is_window(target.hwnd)
            && write_value(write, element, edit, &original);

        match (submitted, verdict) {
            (false, _) => {
                record_failure(&probed.key);
                Err(DialogError::SubmitFailed)
            }
            (true, Verdict::Navigated) => {
                if let Ok(mut cache) = cache.lock() {
                    cache.record_success(
                        probed.key,
                        Capability {
                            automation_id: chosen.automation_id.clone(),
                        },
                    );
                }
                Ok(NavigateReport {
                    automation_id: chosen.automation_id,
                    write,
                    submit: submit_method,
                    restored_file_name: restored,
                })
            }
            (true, Verdict::Closed) => {
                record_failure(&probed.key);
                tracing::warn!("file dialog closed after quick switch submit");
                Err(DialogError::Closed)
            }
            (true, Verdict::Pending) => {
                record_failure(&probed.key);
                Err(DialogError::NotNavigated)
            }
        }
    }

    pub fn current_folder(hwnd: isize) -> Result<PathBuf, DialogError> {
        if !win32::is_window(hwnd) {
            return Err(DialogError::Gone);
        }
        breadcrumb(win32::hwnd(hwnd))
            .and_then(breadcrumb_folder)
            .filter(|path| path.is_dir())
            .ok_or(DialogError::NoFolder)
    }

    /// M4.2: writes `text` into the file-name edit with the rule's single
    /// write method and, when asked, presses Enter once. A bare name (no
    /// folder path known) is first selected in the dialog's list so the
    /// dialog fills in the real name, hidden extension included. What the
    /// dialog does with a file is its own business (open, ask to overwrite,
    /// complain), so nothing is restored after a submit; a failed write or
    /// submit puts the user's text back (fail-open).
    pub fn write_and_submit(
        target: &DialogTarget,
        text: &str,
        press_enter: bool,
        cache: &Mutex<ProbeCache>,
    ) -> Result<Submitted, DialogError> {
        if !win32::is_window(target.hwnd) {
            return Err(DialogError::Gone);
        }
        let dialog = win32::hwnd(target.hwnd);
        let probed = probe_dialog(target, Some(cache));
        let index = probed.chosen.ok_or(DialogError::NoEdit)?;
        let chosen = probed.candidates[index].clone();
        let element = probed.element.as_ref();
        let edit = win32::hwnd(chosen.hwnd);
        let original = read_value(element, edit).unwrap_or_default();
        let write = target.rule.write;
        // A bare name (the dialog's folder is unknown) may lack its hidden
        // extension: select the item like a click so the dialog fills in the
        // real name itself; folders (or no change) fall back to the name.
        let filled_by_dialog = !super::is_absolute_path(text)
            && select_listed(dialog, text)
            && wait_for_fill(element, edit, &original, text);
        if !filled_by_dialog && !write_value(write, element, edit, text) {
            let _ = write_value(write, element, edit, &original);
            if let Ok(mut cache) = cache.lock() {
                cache.record_failure(&probed.key);
            }
            return Err(DialogError::WriteFailed);
        }
        if let Ok(mut cache) = cache.lock() {
            cache.record_success(
                probed.key,
                Capability {
                    automation_id: chosen.automation_id,
                },
            );
        }
        if !press_enter {
            return Ok(Submitted::Written);
        }
        if !submit(target.rule.submit, dialog, edit) {
            let _ = write_value(write, element, edit, &original);
            return Err(DialogError::SubmitFailed);
        }
        let deadline = Instant::now() + NAVIGATION_WAIT;
        while Instant::now() < deadline {
            if !win32::is_window(target.hwnd) {
                return Ok(Submitted::Accepted);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(if win32::is_window(target.hwnd) {
            Submitted::Written
        } else {
            Submitted::Accepted
        })
    }

    /// `cmb2`, the pre-Vista "Look in" combo box.
    const LOOK_IN_COMBO: i32 = 1137;

    fn shell_view(dialog: HWND) -> Option<HWND> {
        win32::descendants(dialog)
            .into_iter()
            .find(|child| win32::class_name(*child) == "SHELLDLL_DefView")
    }

    /// Selects the item shown as `name` in the dialog's list through its
    /// `SelectionItemPattern` — what a click does; the list itself is not
    /// changed. Every call is bounded by the UIA transaction timeout.
    fn select_listed(dialog: HWND, name: &str) -> bool {
        let (Some(view), Some(automation)) = (shell_view(dialog), automation()) else {
            return false;
        };
        // SAFETY: COM calls on this STA worker thread; elements stay here.
        unsafe {
            let selected = || -> Option<()> {
                let cache = automation.CreateCacheRequest().ok()?;
                let list = items_view(&automation, view, &cache)?;
                let entries = control_type_condition(
                    &automation,
                    &[UIA_ListItemControlTypeId, UIA_DataItemControlTypeId],
                )?;
                let named = automation
                    .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))
                    .ok()?;
                let condition = automation.CreateAndCondition(&entries, &named).ok()?;
                list.FindFirst(TreeScope_Descendants, &condition)
                    .ok()?
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                    .ok()?
                    .Select()
                    .ok()
            };
            selected().is_some()
        }
    }

    /// Waits (≤300 ms) for the dialog to put the selected item's real name —
    /// the shown name, possibly plus its extension — into the file-name edit.
    fn wait_for_fill(
        element: Option<&IUIAutomationElement>,
        edit: HWND,
        original: &str,
        name: &str,
    ) -> bool {
        let name = name.to_lowercase();
        let deadline = Instant::now() + CROSS_PROCESS_TIMEOUT;
        loop {
            if let Some(text) = read_value(element, edit) {
                let lower = text.to_lowercase();
                if text != original
                    && (lower == name
                        || lower
                            .strip_prefix(&name)
                            .is_some_and(|rest| rest.starts_with('.')))
                {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn location(hwnd: isize) -> Result<DialogLocation, DialogError> {
        if !win32::is_window(hwnd) {
            return Err(DialogError::Gone);
        }
        let dialog = win32::hwnd(hwnd);
        if let Some(toolbar) = breadcrumb(dialog) {
            let text = get_text(toolbar).unwrap_or_default();
            let folder = parse_address_text(&text);
            return Ok(DialogLocation {
                label: location_label(&text, folder.as_deref()),
                folder,
            });
        }
        // Pre-Vista layout: no path anywhere, only the "Look in" display name.
        let label = win32::descendants(dialog)
            .into_iter()
            .find(|child| {
                win32::control_id(*child) == LOOK_IN_COMBO
                    && win32::class_name(*child).starts_with("ComboBox")
            })
            .and_then(get_text)
            .unwrap_or_default();
        Ok(DialogLocation {
            folder: None,
            label,
        })
    }

    fn control_type_condition(
        automation: &IUIAutomation,
        types: &[UIA_CONTROLTYPE_ID],
    ) -> Option<IUIAutomationCondition> {
        let mut combined: Option<IUIAutomationCondition> = None;
        for control_type in types {
            // SAFETY: COM calls on this STA thread.
            let condition = unsafe {
                automation.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(control_type.0),
                )
            }
            .ok()?;
            combined = Some(match combined {
                // SAFETY: as above.
                Some(previous) => {
                    unsafe { automation.CreateOrCondition(&previous, &condition) }.ok()?
                }
                None => condition,
            });
        }
        combined
    }

    /// The list of the dialog's shell view: a `SysListView32` in the
    /// pre-Vista layout, otherwise the DirectUI items view (`UIItemsView`)
    /// hosted by the view's `DirectUIHWND`. The host is asked directly: the
    /// view element itself does not always link to it (e.g. while hidden).
    fn items_view(
        automation: &IUIAutomation,
        view: HWND,
        cache: &IUIAutomationCacheRequest,
    ) -> Option<IUIAutomationElement> {
        let hosts = win32::descendants(view);
        if let Some(list) = hosts
            .iter()
            .find(|child| win32::class_name(**child) == "SysListView32")
        {
            // SAFETY: COM call on this STA thread; targets one known HWND.
            return unsafe { automation.ElementFromHandle(*list) }.ok();
        }
        let list_types = [UIA_ListControlTypeId, UIA_DataGridControlTypeId];
        let condition = control_type_condition(automation, &list_types)?;
        hosts
            .into_iter()
            .filter(|child| win32::class_name(*child) == "DirectUIHWND")
            .chain(std::iter::once(view))
            .find_map(|host| {
                // SAFETY: COM calls on this STA thread, bounded by the
                // transaction timeout; targets one known HWND.
                unsafe {
                    let element = automation.ElementFromHandle(host).ok()?;
                    if element
                        .CurrentControlType()
                        .is_ok_and(|control_type| list_types.contains(&control_type))
                    {
                        return Some(element);
                    }
                    element
                        .FindFirstBuildCache(TreeScope_Descendants, &condition, cache)
                        .ok()
                }
            })
    }

    fn listed(element: &IUIAutomationElement) -> Option<ListedItem> {
        // SAFETY: cached reads, no cross-process call.
        unsafe {
            let name = element.CachedName().ok()?.to_string();
            if name.trim().is_empty() {
                return None;
            }
            let value = element
                .GetCachedPropertyValue(UIA_ValueValuePropertyId)
                .ok()
                .and_then(|value| BSTR::try_from(&value).ok())
                .map(|value| value.to_string())
                .unwrap_or_default();
            Some(ListedItem { name, value })
        }
    }

    /// Items of the dialog's view: one `FindAllBuildCache` over the list's
    /// children with Name / ControlType / Value batched; groups (grouped
    /// views, This PC) are expanded while `budget` lasts, the rest is
    /// reported as truncated rather than timing the whole read out.
    pub fn list_items(hwnd: isize, budget: Duration) -> Result<DialogItems, DialogError> {
        if !win32::is_window(hwnd) {
            return Err(DialogError::Gone);
        }
        let started = Instant::now();
        let view = shell_view(win32::hwnd(hwnd)).ok_or(DialogError::NoItemsView)?;
        let automation = automation().ok_or(DialogError::NoItemsView)?;
        // SAFETY: COM calls on this STA worker thread; every cross-process
        // request is bounded by the UIA transaction timeout (300 ms).
        unsafe {
            let cache = automation
                .CreateCacheRequest()
                .map_err(|_| DialogError::NoItemsView)?;
            for property in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_ValueValuePropertyId,
            ] {
                cache
                    .AddProperty(property)
                    .map_err(|_| DialogError::NoItemsView)?;
            }
            let list = items_view(&automation, view, &cache).ok_or(DialogError::NoItemsView)?;
            let entries = control_type_condition(
                &automation,
                &[UIA_ListItemControlTypeId, UIA_DataItemControlTypeId],
            )
            .ok_or(DialogError::NoItemsView)?;
            let groups = control_type_condition(&automation, &[UIA_GroupControlTypeId])
                .ok_or(DialogError::NoItemsView)?;
            let either = automation
                .CreateOrCondition(&entries, &groups)
                .map_err(|_| DialogError::NoItemsView)?;
            let children = list
                .FindAllBuildCache(TreeScope_Children, &either, &cache)
                .map_err(|_| DialogError::NoItemsView)?;
            let mut result = DialogItems::default();
            for index in 0..children.Length().unwrap_or(0) {
                if result.items.len() >= MAX_DIALOG_ITEMS {
                    result.truncated = true;
                    break;
                }
                let Ok(child) = children.GetElement(index) else {
                    continue;
                };
                if child.CachedControlType() != Ok(UIA_GroupControlTypeId) {
                    result.items.extend(listed(&child));
                    continue;
                }
                if started.elapsed() >= budget {
                    result.truncated = true;
                    continue;
                }
                let Ok(members) = child.FindAllBuildCache(TreeScope_Children, &entries, &cache)
                else {
                    result.truncated = true;
                    continue;
                };
                for member in 0..members.Length().unwrap_or(0) {
                    if result.items.len() >= MAX_DIALOG_ITEMS {
                        result.truncated = true;
                        break;
                    }
                    if let Ok(element) = members.GetElement(member) {
                        result.items.extend(listed(&element));
                    }
                }
            }
            Ok(result)
        }
    }

    pub fn focused_rect(pid: u32) -> Option<(i32, i32, i32, i32)> {
        let automation = automation()?;
        // SAFETY: COM calls on this STA thread; errors propagate as None.
        unsafe {
            let element = automation.GetFocusedElement().ok()?;
            if u32::try_from(element.CurrentProcessId().ok()?).ok()? != pid {
                return None;
            }
            let bounds = element.CurrentBoundingRectangle().ok()?;
            Some((bounds.left, bounds.top, bounds.right, bounds.bottom))
        }
    }

    pub fn focused_control_type(pid: u32) -> Option<i32> {
        let automation = automation()?;
        // SAFETY: COM calls on this STA thread; errors propagate as None.
        unsafe {
            let element = automation.GetFocusedElement().ok()?;
            if u32::try_from(element.CurrentProcessId().ok()?).ok()? != pid {
                return None;
            }
            element.CurrentControlType().ok().map(|kind| kind.0)
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{
        DialogError, DialogItems, DialogLocation, DialogTarget, NavigateReport, ProbeCache,
        ProbeReport, Submitted,
    };
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Duration;

    pub fn focused_rect(_pid: u32) -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub fn focused_control_type(_pid: u32) -> Option<i32> {
        None
    }

    pub fn probe(_target: &DialogTarget) -> Result<ProbeReport, DialogError> {
        Err(DialogError::Gone)
    }

    pub fn navigate(
        _target: &DialogTarget,
        _folder: &Path,
        _cache: &Mutex<ProbeCache>,
    ) -> Result<NavigateReport, DialogError> {
        Err(DialogError::Gone)
    }

    pub fn current_folder(_hwnd: isize) -> Result<PathBuf, DialogError> {
        Err(DialogError::Gone)
    }

    pub fn write_and_submit(
        _target: &DialogTarget,
        _text: &str,
        _press_enter: bool,
        _cache: &Mutex<ProbeCache>,
    ) -> Result<Submitted, DialogError> {
        Err(DialogError::Gone)
    }

    pub fn location(_hwnd: isize) -> Result<DialogLocation, DialogError> {
        Err(DialogError::Gone)
    }

    pub fn list_items(_hwnd: isize, _budget: Duration) -> Result<DialogItems, DialogError> {
        Err(DialogError::Gone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(id: &str, hwnd: isize) -> EditCandidate {
        EditCandidate {
            automation_id: id.into(),
            hwnd,
            enabled: true,
            offscreen: false,
        }
    }

    fn anchors(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn chooses_anchor_order_then_first_usable_edit() {
        let mut hidden_open = edit("1148", 1);
        hidden_open.offscreen = true;
        let candidates = vec![edit("search", 5), hidden_open, edit("1001", 2)];
        assert_eq!(
            choose_edit(&candidates, &anchors(&["1148", "1001"])),
            Some(2)
        );
        assert_eq!(choose_edit(&candidates, &anchors(&["9999"])), Some(0));
        let mut disabled = edit("1148", 3);
        disabled.enabled = false;
        assert_eq!(choose_edit(&[disabled], &anchors(&["1148"])), None);
        assert_eq!(choose_edit(&[], &anchors(&["1148"])), None);
    }

    #[test]
    fn ignores_visibility_when_the_whole_dialog_is_hidden() {
        let mut address = edit("41477", 1);
        address.offscreen = true;
        let mut file_name = edit("1001", 2);
        file_name.offscreen = true;
        let candidates = vec![address, file_name];
        assert_eq!(
            choose_edit(&candidates, &anchors(&["1148", "1001"])),
            Some(1)
        );
    }

    #[test]
    fn parses_localized_breadcrumb_text() {
        assert_eq!(
            parse_address_text(r"Address: C:\Users\ser"),
            Some(PathBuf::from(r"C:\Users\ser"))
        );
        assert_eq!(
            parse_address_text(r"地址: D:\工作\项目"),
            Some(PathBuf::from(r"D:\工作\项目"))
        );
        assert_eq!(
            parse_address_text(r"Adresse : \\nas\share\docs"),
            Some(PathBuf::from(r"\\nas\share\docs"))
        );
        assert_eq!(
            parse_address_text("Address: Local Disk (C:)"),
            Some(PathBuf::from(r"C:\"))
        );
        assert_eq!(parse_address_text("Address: This PC"), None);
        assert_eq!(parse_address_text(r"Address: Libraries\Documents"), None);
        assert_eq!(parse_address_text(""), None);
    }

    #[test]
    fn compares_folders_case_and_separator_insensitively() {
        assert!(same_folder(Path::new(r"C:\Work\"), Path::new(r"c:\work")));
        assert!(same_folder(Path::new("C:/Work"), Path::new(r"C:\Work")));
        assert!(!same_folder(
            Path::new(r"C:\Work"),
            Path::new(r"C:\Workspace")
        ));
    }

    #[test]
    fn navigation_needs_breadcrumb_evidence_or_a_consumed_path() {
        let folder = Path::new(r"C:\Target");
        let written = r"C:\Target";
        let modern = |shown: Option<&str>, text: Option<&str>| Observation {
            dialog_alive: true,
            has_breadcrumb: true,
            breadcrumb: shown.map(PathBuf::from),
            edit_text: text.map(str::to_owned),
        };
        // The edit being cleared is not enough for breadcrumb dialogs.
        assert_eq!(
            judge_navigation(&modern(Some(r"C:\Old"), Some("")), folder, written),
            Verdict::Pending
        );
        assert_eq!(
            judge_navigation(&modern(Some(r"c:\target\"), Some("")), folder, written),
            Verdict::Navigated
        );
        let legacy = |text: Option<&str>| Observation {
            dialog_alive: true,
            has_breadcrumb: false,
            breadcrumb: None,
            edit_text: text.map(str::to_owned),
        };
        assert_eq!(
            judge_navigation(&legacy(Some(written)), folder, written),
            Verdict::Pending
        );
        assert_eq!(
            judge_navigation(&legacy(Some("")), folder, written),
            Verdict::Navigated
        );
        let closed = Observation {
            dialog_alive: false,
            ..legacy(None)
        };
        assert_eq!(judge_navigation(&closed, folder, written), Verdict::Closed);
    }

    #[test]
    fn probe_key_ignores_edit_order_and_duplicates() {
        let first = ProbeKey::new("a.exe", "#32770", &[edit("1148", 1), edit("x", 2)]);
        let second = ProbeKey::new(
            "a.exe",
            "#32770",
            &[edit("x", 9), edit("1148", 8), edit("x", 7)],
        );
        assert_eq!(first, second);
        assert_ne!(first, ProbeKey::new("b.exe", "#32770", &[edit("1148", 1)]));
    }

    #[test]
    fn probe_cache_remembers_success_and_evicts_on_failure() {
        let mut cache = ProbeCache::default();
        let key = ProbeKey::new("a.exe", "#32770", &[edit("1001", 1)]);
        assert!(cache.is_empty());
        let capability = Capability {
            automation_id: "1001".into(),
        };
        cache.record_success(key.clone(), capability.clone());
        assert_eq!(cache.get(&key), Some(&capability));
        cache.record_failure(&key);
        assert!(cache.get(&key).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn missing_dialog_is_reported_without_blocking() {
        let service = DialogService::default();
        let target = DialogTarget {
            hwnd: 0,
            exe: "notepad.exe".into(),
            class: "#32770".into(),
            rule: crate::compat::default_rules()[0].clone(),
        };
        assert_eq!(service.probe(target.clone()), Err(DialogError::Gone));
        assert_eq!(
            service.navigate(target.clone(), Path::new(r"C:\")),
            Err(DialogError::Gone)
        );
        assert_eq!(service.current_folder(0), Err(DialogError::Gone));
        assert_eq!(service.cached_shapes(), 0);
        assert_eq!(
            service.submit_path(target.clone(), r"C:\a.txt".into(), SubmitMode::Accept),
            Err(DialogError::Gone)
        );
        let reader = DialogReader::default();
        assert_eq!(reader.items(0), Err(DialogError::Gone));
        assert_eq!(reader.location(0), Err(DialogError::Gone));
        assert_eq!(reader.probe(target), Err(DialogError::Gone));
    }

    fn shown(name: &str) -> ListedItem {
        ListedItem {
            name: name.into(),
            value: String::new(),
        }
    }

    fn entry(name: &str, is_dir: bool) -> DiskEntry {
        DiskEntry {
            name: name.into(),
            is_dir,
            hidden: false,
        }
    }

    #[test]
    fn resolves_hidden_extensions_duplicates_and_folders_against_the_disk() {
        let folder = Path::new(r"C:\Work");
        let disk = [
            entry("Report.pdf", false),
            entry("Report.docx", false),
            entry("Report", true),
            entry("notes.txt", false),
            entry("v1.2", true),
        ];
        let listed = [
            shown("Report"),
            shown("Report"),
            shown("Report"),
            shown("NOTES.TXT"),
            shown("v1.2"),
            shown("文档"),
        ];
        let items = resolve_items(&listed, Some(folder), &disk);
        let real: Vec<(&str, bool, Option<&str>)> = items
            .iter()
            .map(|item| {
                (
                    item.file_name.as_str(),
                    item.is_folder,
                    item.path.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            real,
            vec![
                // The exact name wins first, then the extension-less stems in name order.
                ("Report", true, Some(r"C:\Work\Report")),
                ("Report.docx", false, Some(r"C:\Work\Report.docx")),
                ("Report.pdf", false, Some(r"C:\Work\Report.pdf")),
                ("notes.txt", false, Some(r"C:\Work\notes.txt")),
                ("v1.2", true, Some(r"C:\Work\v1.2")),
                // A localized name without a disk match keeps no path.
                ("文档", false, None),
            ]
        );
        // What the dialog shows stays the display name.
        assert_eq!(items[1].display_name, "Report");
        assert!(items.iter().all(|item| item.pidl.is_empty()));
    }

    #[test]
    fn resolves_value_paths_and_drive_roots_without_a_folder() {
        let listed = [
            ListedItem {
                name: "Budget".into(),
                value: r"\\nas\share\Budget.xlsx".into(),
            },
            shown("Local Disk (C:)"),
            shown("Documents"),
        ];
        let items = resolve_items(&listed, None, &[]);
        assert_eq!(items[0].path.as_deref(), Some(r"\\nas\share\Budget.xlsx"));
        assert_eq!(items[0].file_name, "Budget.xlsx");
        assert_eq!(items[1].path.as_deref(), Some(r"C:\"));
        assert!(items[1].is_folder);
        assert_eq!(items[2].path, None);
        // Inside a real folder a name never becomes a drive.
        let inside = resolve_items(&[shown("Backup (D:)")], Some(Path::new(r"C:\W")), &[]);
        assert_eq!(inside[0].path, None);
    }

    #[test]
    fn disk_listing_hides_system_files_and_lists_folders_first() {
        let mut hidden = entry("desktop.ini", false);
        hidden.hidden = true;
        let disk = [
            entry("b.txt", false),
            hidden,
            entry("Zeta", true),
            entry("a.txt", false),
        ];
        let names: Vec<String> = disk_items(Path::new(r"D:\X"), &disk)
            .into_iter()
            .map(|item| item.path.unwrap())
            .collect();
        assert_eq!(names, vec![r"D:\X\Zeta", r"D:\X\a.txt", r"D:\X\b.txt"]);
    }

    #[test]
    fn reads_a_real_folder_with_flags_and_a_cap() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("报告.txt"), "x").unwrap();
        std::fs::create_dir(directory.path().join("sub")).unwrap();
        let (mut entries, truncated) = read_folder(directory.path(), 10).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        assert!(!truncated);
        assert_eq!(entries, vec![entry("sub", true), entry("报告.txt", false)]);
        let (entries, truncated) = read_folder(directory.path(), 1).unwrap();
        assert!(truncated && entries.len() == 1);
        assert!(read_folder(&directory.path().join("missing"), 10).is_err());
        let reader = DialogReader::default();
        assert_eq!(reader.read_folder(directory.path()).unwrap().0.len(), 2);
    }

    #[test]
    fn labels_locations_from_the_folder_or_the_breadcrumb() {
        assert_eq!(
            location_label(r"Address: C:\Users\ser", Some(Path::new(r"C:\Users\ser"))),
            "ser"
        );
        assert_eq!(
            location_label("Address: C:\\", Some(Path::new(r"C:\"))),
            r"C:\"
        );
        assert_eq!(location_label("地址: 此电脑", None), "此电脑");
        assert_eq!(location_label("Libraries", None), "Libraries");
    }
}
