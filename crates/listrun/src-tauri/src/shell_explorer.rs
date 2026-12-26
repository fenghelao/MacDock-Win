//! Explorer access through `IShellWindows` → `IShellBrowser` →
//! `QueryActiveShellView` → `IFolderView2`.
//!
//! All COM work happens on dedicated STA workers; only plain data (window
//! handles, paths and ID-list bytes) crosses threads. On Windows 11 one
//! Explorer frame can host several tabs, each a separate `IShellWindows` entry
//! sharing the frame's HWND, so the active tab is identified by comparing each
//! browser's `ShellTabWindowClass` window with the frame's first (active) tab
//! window (pitfall #10).
//!
//! M4.1 reads the whole view of the active tab for the filter popup. Calls
//! into the Explorer process run on the `shell-explorer` worker with the 300 ms
//! cross-process deadline: the view is captured as one `CIDA` ID-list array
//! (a single `IDataObject::GetData`, never one call per item). Names are then
//! resolved *in our process* on the separate `shell-names` worker by binding
//! the folder locally, so a large folder never holds the cross-process worker.
//! Items are addressed by PIDL only — view indexes change on sort/refresh
//! (pitfall #7) — and virtual folders simply have items without a path
//! (pitfall #8).

use crate::filter_engine::Identity;
use crate::sta_worker::{StaWorker, WorkerError, CROSS_PROCESS_TIMEOUT};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Deadline for resolving the names of a captured view in our own process.
pub const NAMES_TIMEOUT: Duration = Duration::from_millis(1500);
/// Name resolution stops (and reports truncation) after this long.
const NAMES_BUDGET: Duration = Duration::from_millis(1000);
/// At most this many items of one view are listed.
pub const MAX_VIEW_ITEMS: usize = 20_000;
/// How long a reveal waits for the navigated view before giving up.
const REVEAL_WAIT: Duration = Duration::from_millis(2000);
const REVEAL_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExplorerError {
    #[error("no Explorer window is open")]
    NoWindow,
    #[error("Explorer window is not registered with the shell")]
    NotFound,
    #[error("cannot tell which Explorer tab is active")]
    AmbiguousTab,
    #[error("Explorer location has no file-system path")]
    VirtualFolder,
    #[error("Explorer shows a different folder now")]
    FolderChanged,
    #[error("the item could not be selected in Explorer")]
    NotSelected,
    #[error("access to the folder was denied")]
    AccessDenied,
    #[error("shell COM call failed: {0}")]
    Com(String),
    #[error(transparent)]
    Worker(#[from] WorkerError),
}

/// One `IShellWindows` entry: its frame HWND and its tab window (if any).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellEntry {
    pub frame: isize,
    pub tab: Option<isize>,
}

/// One item of an Explorer view (plain data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderItem {
    /// Child ID list relative to the view's folder, as the view reported it.
    pub pidl: Vec<u8>,
    /// Name as Explorer shows it (extension possibly hidden, localized).
    pub display_name: String,
    /// Real (parsing) name inside the folder, e.g. `Report.docx`.
    pub file_name: String,
    /// File-system path; `None` for virtual items (This PC, Recycle Bin, ...).
    pub path: Option<String>,
    pub is_folder: bool,
}

impl FolderItem {
    pub fn identity(&self) -> Identity {
        Identity::of(self.path.as_deref(), &self.pidl)
    }
}

/// What the active tab of an Explorer frame shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderView {
    pub frame: isize,
    /// Absolute ID list of the view's folder.
    pub folder_pidl: Vec<u8>,
    pub folder_name: String,
    /// `None` when the folder is virtual (This PC, Libraries, Recycle Bin).
    pub folder_path: Option<PathBuf>,
    pub items: Vec<FolderItem>,
    /// Not every item could be listed (item cap or time budget reached).
    pub truncated: bool,
}

/// Cross-process part of a view read: ID lists only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub folder_pidl: Vec<u8>,
    pub folder_name: String,
    pub folder_path: Option<PathBuf>,
    pub children: Vec<Vec<u8>>,
    pub truncated: bool,
}

/// Picks the entry for the active tab of `frame`. Never guesses between
/// several tabs of the same frame (pitfall #10).
pub fn select_active_tab(
    entries: &[ShellEntry],
    frame: isize,
    active_tab: Option<isize>,
) -> Result<usize, ExplorerError> {
    let candidates: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.frame == frame)
        .map(|(index, _)| index)
        .collect();
    if candidates.is_empty() {
        return Err(ExplorerError::NotFound);
    }
    if let Some(active_tab) = active_tab {
        if let Some(index) = candidates
            .iter()
            .copied()
            .find(|index| entries[*index].tab == Some(active_tab))
        {
            return Ok(index);
        }
    }
    match candidates.as_slice() {
        [only] => Ok(*only),
        _ => Err(ExplorerError::AmbiguousTab),
    }
}

/// Validates a shell-reported file-system path (pitfalls #8/#9): virtual
/// folders, `shell:` monikers and empty names are rejected; the `\\?\` long
/// path prefix is removed because dialogs do not accept it.
pub fn usable_folder(raw: &str) -> Result<PathBuf, ExplorerError> {
    let trimmed = raw.trim().trim_matches('\0');
    if trimmed.is_empty()
        || trimmed.starts_with("::")
        || trimmed.to_ascii_lowercase().starts_with("shell:")
    {
        return Err(ExplorerError::VirtualFolder);
    }
    let unprefixed = if let Some(unc) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = trimmed.strip_prefix(r"\\?\") {
        local.to_owned()
    } else {
        trimmed.to_owned()
    };
    let bytes = unprefixed.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let unc = unprefixed.starts_with(r"\\") && unprefixed.len() > 2;
    if !drive && !unc {
        return Err(ExplorerError::VirtualFolder);
    }
    if drive && bytes.len() == 2 {
        return Ok(PathBuf::from(format!("{unprefixed}\\")));
    }
    Ok(PathBuf::from(unprefixed))
}

/// Reads one ID list (a run of `SHITEMID`s ending in a zero `cb`) starting at
/// `offset`, including its 2-byte terminator. Malformed data yields `None`.
pub fn id_list_at(bytes: &[u8], offset: usize) -> Option<Vec<u8>> {
    let mut cursor = offset;
    loop {
        let size_bytes = bytes.get(cursor..cursor.checked_add(2)?)?;
        let size = usize::from(u16::from_le_bytes([size_bytes[0], size_bytes[1]]));
        if size == 0 {
            return Some(bytes[offset..cursor + 2].to_vec());
        }
        if size < 2 || cursor.checked_add(size)? > bytes.len() {
            return None;
        }
        cursor += size;
    }
}

/// Parses a `CFSTR_SHELLIDLIST` (`CIDA`) block: `cidl`, then `cidl + 1`
/// offsets — the parent folder's ID list followed by each child's.
pub fn parse_id_list_array(bytes: &[u8]) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let read_u32 = |at: usize| -> Option<usize> {
        let raw = bytes.get(at..at.checked_add(4)?)?;
        usize::try_from(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]])).ok()
    };
    let count = read_u32(0)?;
    let header = count.checked_add(1)?.checked_mul(4)?.checked_add(4)?;
    if header > bytes.len() {
        return None;
    }
    let parent = id_list_at(bytes, read_u32(4)?)?;
    let children = (0..count)
        .map(|index| id_list_at(bytes, read_u32(8 + index * 4)?))
        .collect::<Option<Vec<_>>>()?;
    Some((parent, children))
}

/// Appends a relative ID list to an absolute one.
pub fn join_id_lists(parent: &[u8], child: &[u8]) -> Vec<u8> {
    let stem = parent.len().saturating_sub(2);
    let mut joined = parent[..stem].to_vec();
    joined.extend_from_slice(child);
    joined
}

/// Splits an absolute ID list into its parent and last (child) item.
pub fn split_last_id(pidl: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let whole = id_list_at(pidl, 0)?;
    let mut cursor = 0;
    let mut last = None;
    while usize::from(u16::from_le_bytes([whole[cursor], whole[cursor + 1]])) != 0 {
        last = Some(cursor);
        cursor += usize::from(u16::from_le_bytes([whole[cursor], whole[cursor + 1]]));
    }
    let last = last?;
    let mut parent = whole[..last].to_vec();
    parent.extend_from_slice(&[0, 0]);
    Some((parent, whole[last..].to_vec()))
}

/// Explorer access service; owns its STA threads.
pub struct ExplorerService {
    /// Cross-process calls into explorer.exe (hard 300 ms deadline).
    worker: StaWorker,
    /// Local shell-namespace work in our own process.
    names: StaWorker,
}

impl Default for ExplorerService {
    fn default() -> Self {
        Self {
            worker: StaWorker::new("shell-explorer", CROSS_PROCESS_TIMEOUT),
            names: StaWorker::new("shell-names", NAMES_TIMEOUT),
        }
    }
}

impl ExplorerService {
    /// Current folder of the active tab in the Explorer frame `frame`.
    pub fn active_folder(&self, frame: isize) -> Result<PathBuf, ExplorerError> {
        self.worker.call(move || platform::active_folder(frame))?
    }

    /// First candidate frame whose active tab has a file-system folder.
    pub fn first_usable_folder(&self, frames: &[isize]) -> Result<PathBuf, ExplorerError> {
        let mut last_error = ExplorerError::NoWindow;
        for frame in frames {
            match self.active_folder(*frame) {
                Ok(path) => return Ok(path),
                // A hung Explorer will not answer for the next frame either.
                Err(ExplorerError::Worker(error)) => return Err(ExplorerError::Worker(error)),
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    /// Everything the active tab of `frame` lists, with names resolved.
    pub fn snapshot(&self, frame: isize) -> Result<FolderView, ExplorerError> {
        let Capture {
            folder_pidl,
            folder_name,
            folder_path,
            children,
            truncated,
        } = self.worker.call(move || platform::capture(frame))??;
        let bind_to = folder_pidl.clone();
        let (items, out_of_time) = self
            .names
            .call(move || platform::resolve(&bind_to, &children, NAMES_BUDGET))??;
        Ok(FolderView {
            frame,
            folder_pidl,
            folder_name,
            folder_path,
            items,
            truncated: truncated || out_of_time,
        })
    }

    /// Selects `children` (relative to `folder_pidl`) in the active tab; the
    /// first one is focused and scrolled into view, the rest are added to the
    /// selection. With `open`, the default verb runs on the selection.
    /// Fails with [`ExplorerError::FolderChanged`] if the tab moved on.
    pub fn select(
        &self,
        frame: isize,
        folder_pidl: Vec<u8>,
        children: Vec<Vec<u8>>,
        open: bool,
    ) -> Result<(), ExplorerError> {
        self.worker
            .call(move || platform::select(frame, &folder_pidl, &children, open))?
    }

    /// Navigates the active tab to the folder containing `path` and selects
    /// the item there (whole-disk results).
    pub fn reveal(&self, frame: isize, path: &Path) -> Result<(), ExplorerError> {
        let target = path.to_path_buf();
        let absolute = self.names.call(move || platform::parse_path(&target))??;
        let (parent, child) = split_last_id(&absolute).ok_or(ExplorerError::VirtualFolder)?;
        let navigate_to = parent.clone();
        self.worker
            .call(move || platform::navigate(frame, &navigate_to))??;
        let deadline = Instant::now() + REVEAL_WAIT;
        loop {
            let (parent, child) = (parent.clone(), child.clone());
            match self
                .worker
                .call(move || platform::select(frame, &parent, &[child], false))?
            {
                Ok(()) => return Ok(()),
                // Navigation is asynchronous: wait for the view to arrive.
                Err(ExplorerError::FolderChanged | ExplorerError::NotSelected)
                    if Instant::now() < deadline =>
                {
                    std::thread::sleep(REVEAL_POLL);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{
        parse_id_list_array, select_active_tab, usable_folder, Capture, ExplorerError, FolderItem,
        ShellEntry, MAX_VIEW_ITEMS,
    };
    use crate::win_context::win32;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use windows::core::{s, w, Interface, HSTRING, PCSTR, PWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoTaskMemFree, IDataObject, IServiceProvider, CLSCTX_LOCAL_SERVER,
        DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL,
    };
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::ReleaseStgMedium;
    use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
    use windows::Win32::UI::Shell::{
        IFolderView2, ILIsEqual, IShellBrowser, IShellFolder, IShellItem, IShellView,
        IShellWindows, IWebBrowser2, SHBindToObject, SHGetDesktopFolder, SHGetIDListFromObject,
        SHParseDisplayName, SID_STopLevelBrowser, ShellWindows, StrRetToStrW, _SVGIO,
        CFSTR_SHELLIDLIST, SBSP_ABSOLUTE, SBSP_SAMEBROWSER, SHGDNF, SHGDN_FORPARSING,
        SHGDN_INFOLDER, SIGDN, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, SVGIO_ALLVIEW,
        SVGIO_FLAG_VIEWORDER, SVSI_DESELECTOTHERS, SVSI_ENSUREVISIBLE, SVSI_FOCUSED, SVSI_SELECT,
    };
    use windows::Win32::UI::WindowsAndMessaging::FindWindowExW;

    /// Per-item fallback enumeration must leave room inside the 300 ms call.
    const PER_ITEM_BUDGET: Duration = Duration::from_millis(200);
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

    fn com(error: windows::core::Error) -> ExplorerError {
        if error.code().0 == E_ACCESSDENIED {
            return ExplorerError::AccessDenied;
        }
        ExplorerError::Com(format!("{:#010x}", error.code().0))
    }

    fn as_id_list(bytes: &[u8]) -> *const ITEMIDLIST {
        bytes.as_ptr().cast()
    }

    /// The active tab's browser of `frame` (pitfall #10).
    fn active_browser(frame: isize) -> Result<IShellBrowser, ExplorerError> {
        if !win32::is_window(frame) {
            return Err(ExplorerError::NoWindow);
        }
        // SAFETY: all COM objects below are created and released on this STA thread.
        unsafe {
            let windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).map_err(com)?;
            let active_tab = FindWindowExW(
                Some(win32::hwnd(frame)),
                None,
                w!("ShellTabWindowClass"),
                None,
            )
            .ok()
            .map(win32::raw);
            let mut entries = Vec::new();
            let mut browsers = Vec::new();
            for index in 0..windows.Count().map_err(com)? {
                let Ok(dispatch) = windows.Item(&VARIANT::from(index)) else {
                    continue;
                };
                let Ok(browser_app) = dispatch.cast::<IWebBrowser2>() else {
                    continue;
                };
                let Ok(handle) = browser_app.HWND() else {
                    continue;
                };
                if handle.0 != frame {
                    continue;
                }
                let Ok(provider) = dispatch.cast::<IServiceProvider>() else {
                    continue;
                };
                let Ok(browser) = provider.QueryService::<IShellBrowser>(&SID_STopLevelBrowser)
                else {
                    continue;
                };
                let tab = browser.GetWindow().ok().map(win32::raw);
                entries.push(ShellEntry { frame, tab });
                browsers.push(browser);
            }
            let index = select_active_tab(&entries, frame, active_tab)?;
            Ok(browsers.swap_remove(index))
        }
    }

    fn active_view(frame: isize) -> Result<IShellView, ExplorerError> {
        let browser = active_browser(frame)?;
        // SAFETY: same-thread COM call on a live browser.
        unsafe { browser.QueryActiveShellView() }.map_err(com)
    }

    fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
        // SAFETY: the returned string is owned by us and freed once.
        unsafe {
            let name = item.GetDisplayName(kind).ok()?;
            let text = name.to_string().ok();
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            text
        }
    }

    /// Copies an object's absolute ID list into owned bytes.
    fn id_list_of(object: &IShellItem) -> Result<Vec<u8>, ExplorerError> {
        // SAFETY: the returned ID list is ours; it is copied and freed once.
        unsafe {
            let pidl = SHGetIDListFromObject(object).map_err(com)?;
            let bytes = copy_id_list(pidl);
            CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
            bytes.ok_or_else(|| ExplorerError::Com("malformed ID list".into()))
        }
    }

    /// # Safety
    /// `pidl` must be null or point to a valid ID list.
    unsafe fn copy_id_list(pidl: *const ITEMIDLIST) -> Option<Vec<u8>> {
        if pidl.is_null() {
            return None;
        }
        // SAFETY: guaranteed by the caller.
        let size = unsafe { windows::Win32::UI::Shell::ILGetSize(Some(pidl)) } as usize;
        if size < 2 {
            return None;
        }
        // SAFETY: ILGetSize reports the full size including the terminator.
        let bytes = unsafe { std::slice::from_raw_parts(pidl.cast::<u8>(), size) };
        super::id_list_at(bytes, 0)
    }

    fn same_id_list(left: &[u8], right: &[u8]) -> bool {
        // SAFETY: both are well-formed ID lists owned by the caller.
        left == right || unsafe { ILIsEqual(as_id_list(left), as_id_list(right)) }.as_bool()
    }

    pub fn active_folder(frame: isize) -> Result<PathBuf, ExplorerError> {
        let view = active_view(frame)?;
        // SAFETY: same-thread COM calls on a live view.
        unsafe {
            let folder_view: IFolderView2 = view.cast().map_err(com)?;
            let folder: IShellItem = folder_view.GetFolder().map_err(com)?;
            let text =
                display_name(&folder, SIGDN_FILESYSPATH).ok_or(ExplorerError::VirtualFolder)?;
            usable_folder(&text)
        }
    }

    pub fn capture(frame: isize) -> Result<Capture, ExplorerError> {
        capture_view(&active_view(frame)?)
    }

    /// Reads the folder and every item's ID list from `view`.
    pub fn capture_view(view: &IShellView) -> Result<Capture, ExplorerError> {
        let started = Instant::now();
        // SAFETY: same-thread COM calls on a live view.
        unsafe {
            let folder_view: IFolderView2 = view.cast().map_err(com)?;
            let folder: IShellItem = folder_view.GetFolder().map_err(com)?;
            let folder_pidl = id_list_of(&folder)?;
            let folder_name = display_name(&folder, SIGDN_NORMALDISPLAY).unwrap_or_default();
            let folder_path =
                display_name(&folder, SIGDN_FILESYSPATH).and_then(|path| usable_folder(&path).ok());
            let count =
                usize::try_from(folder_view.ItemCount(SVGIO_ALLVIEW).map_err(com)?).unwrap_or(0);
            let mut children = Vec::new();
            if count > 0 {
                // One marshalled call for the whole view; fall back to one
                // call per item when the view's data object is unusable or its
                // parent is not the view folder (search results, libraries).
                children = match view_id_lists(&folder_view) {
                    Some((parent, listed)) if same_id_list(&parent, &folder_pidl) => listed,
                    _ => per_item_id_lists(&folder_view, count, started)?,
                };
            }
            let truncated = children.len() < count || count > MAX_VIEW_ITEMS;
            children.truncate(MAX_VIEW_ITEMS);
            Ok(Capture {
                folder_pidl,
                folder_name,
                folder_path,
                children,
                truncated,
            })
        }
    }

    /// `CFSTR_SHELLIDLIST` of all items in view order. This is the view's own
    /// data object, not the clipboard (pitfall #11).
    fn view_id_lists(folder_view: &IFolderView2) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
        // SAFETY: standard IDataObject protocol; the medium is released once.
        unsafe {
            let data: IDataObject = folder_view
                .Items(_SVGIO(SVGIO_ALLVIEW.0 | SVGIO_FLAG_VIEWORDER.0))
                .ok()?;
            let format = RegisterClipboardFormatW(CFSTR_SHELLIDLIST);
            let request = FORMATETC {
                cfFormat: u16::try_from(format).ok()?,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            let mut medium = data.GetData(&request).ok()?;
            let mut bytes = None;
            if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                let global = medium.u.hGlobal;
                let size = GlobalSize(global);
                let start = GlobalLock(global);
                if !start.is_null() && size > 0 {
                    bytes = Some(std::slice::from_raw_parts(start.cast::<u8>(), size).to_vec());
                    let _ = GlobalUnlock(global);
                }
            }
            ReleaseStgMedium(&mut medium);
            parse_id_list_array(&bytes?)
        }
    }

    fn per_item_id_lists(
        folder_view: &IFolderView2,
        count: usize,
        started: Instant,
    ) -> Result<Vec<Vec<u8>>, ExplorerError> {
        let mut children = Vec::new();
        for index in 0..count.min(MAX_VIEW_ITEMS) {
            if started.elapsed() > PER_ITEM_BUDGET {
                break;
            }
            // SAFETY: the view returns an owned child ID list, freed once.
            unsafe {
                let Ok(pidl) = folder_view.Item(index as i32) else {
                    continue;
                };
                if let Some(bytes) = copy_id_list(pidl) {
                    children.push(bytes);
                }
                CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
            }
        }
        if children.is_empty() {
            return Err(ExplorerError::Com("view items unavailable".into()));
        }
        Ok(children)
    }

    fn name_of(folder: &IShellFolder, child: &[u8], flags: SHGDNF) -> Option<String> {
        // SAFETY: STRRET is converted into an owned string that is freed once.
        unsafe {
            let mut value = STRRET::default();
            folder
                .GetDisplayNameOf(as_id_list(child), flags, &mut value)
                .ok()?;
            let mut text = PWSTR::null();
            StrRetToStrW(&mut value, Some(as_id_list(child)), &mut text).ok()?;
            let result = text.to_string().ok();
            CoTaskMemFree(Some(text.0 as *const core::ffi::c_void));
            result.filter(|name| !name.is_empty())
        }
    }

    /// Resolves names and attributes of captured items in our own process.
    pub fn resolve(
        folder_pidl: &[u8],
        children: &[Vec<u8>],
        budget: Duration,
    ) -> Result<(Vec<FolderItem>, bool), ExplorerError> {
        let started = Instant::now();
        // SAFETY: local shell namespace calls on this STA thread.
        let folder: IShellFolder = unsafe {
            if folder_pidl.len() <= 2 {
                SHGetDesktopFolder().map_err(com)?
            } else {
                SHBindToObject(None, as_id_list(folder_pidl), None).map_err(com)?
            }
        };
        let mut items = Vec::with_capacity(children.len());
        for child in children {
            if started.elapsed() > budget {
                return Ok((items, true));
            }
            let Some(display_name) = name_of(&folder, child, SHGDN_INFOLDER) else {
                continue;
            };
            let file_name = name_of(
                &folder,
                child,
                SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FORPARSING.0),
            )
            .filter(|name| !name.starts_with("::"))
            .unwrap_or_else(|| display_name.clone());
            let path = name_of(&folder, child, SHGDN_FORPARSING)
                .and_then(|raw| usable_folder(&raw).ok())
                .map(|path| path.to_string_lossy().into_owned());
            // Only cheap attributes: no SFGAO_VALIDATE, which could hit the
            // network or hydrate cloud placeholders (pitfall #8).
            let mut attributes = SFGAO_FOLDER.0 | SFGAO_STREAM.0;
            // SAFETY: one valid child ID list; `attributes` is in/out.
            let known = unsafe {
                folder
                    .GetAttributesOf(&[as_id_list(child)], &mut attributes)
                    .is_ok()
            };
            let is_folder =
                known && attributes & SFGAO_FOLDER.0 != 0 && attributes & SFGAO_STREAM.0 == 0;
            items.push(FolderItem {
                pidl: child.clone(),
                display_name,
                file_name,
                path,
                is_folder,
            });
        }
        Ok((items, false))
    }

    pub fn select(
        frame: isize,
        folder_pidl: &[u8],
        children: &[Vec<u8>],
        open: bool,
    ) -> Result<(), ExplorerError> {
        select_in_view(&active_view(frame)?, folder_pidl, children, open)
    }

    /// Selects by ID list in `view`, after checking it still shows `folder_pidl`.
    pub fn select_in_view(
        view: &IShellView,
        folder_pidl: &[u8],
        children: &[Vec<u8>],
        open: bool,
    ) -> Result<(), ExplorerError> {
        // SAFETY: same-thread COM calls on a live view; ID lists outlive the calls.
        unsafe {
            let folder_view: IFolderView2 = view.cast().map_err(com)?;
            let folder: IShellItem = folder_view.GetFolder().map_err(com)?;
            if !same_id_list(&id_list_of(&folder)?, folder_pidl) {
                return Err(ExplorerError::FolderChanged);
            }
            for (index, child) in children.iter().enumerate() {
                let flags = if index == 0 {
                    SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0
                } else {
                    SVSI_SELECT.0
                };
                view.SelectItem(as_id_list(child), flags as u32)
                    .map_err(|_| ExplorerError::NotSelected)?;
            }
            if !children.is_empty() && !folder_view.GetSelectedItem(-1).is_ok_and(|at| at >= 0) {
                return Err(ExplorerError::NotSelected);
            }
            if open {
                folder_view
                    .InvokeVerbOnSelection(PCSTR::null())
                    .or_else(|_| folder_view.InvokeVerbOnSelection(s!("open")))
                    .map_err(com)?;
            }
            Ok(())
        }
    }

    pub fn navigate(frame: isize, folder_pidl: &[u8]) -> Result<(), ExplorerError> {
        let browser = active_browser(frame)?;
        // SAFETY: same-thread COM calls; the ID list outlives the calls.
        unsafe {
            if let Ok(view) = browser.QueryActiveShellView() {
                let current = view
                    .cast::<IFolderView2>()
                    .and_then(|folder_view| folder_view.GetFolder::<IShellItem>());
                if let Ok(current) = current {
                    if id_list_of(&current).is_ok_and(|pidl| same_id_list(&pidl, folder_pidl)) {
                        return Ok(());
                    }
                }
            }
            browser
                .BrowseObject(as_id_list(folder_pidl), SBSP_SAMEBROWSER | SBSP_ABSOLUTE)
                .map_err(com)
        }
    }

    /// Absolute ID list of a file-system path (local namespace call).
    pub fn parse_path(path: &Path) -> Result<Vec<u8>, ExplorerError> {
        let text = HSTRING::from(path.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: `pidl` receives an owned ID list that is copied and freed.
        unsafe {
            SHParseDisplayName(&text, None, &mut pidl, 0, None).map_err(com)?;
            let bytes = copy_id_list(pidl);
            CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
            bytes.ok_or(ExplorerError::VirtualFolder)
        }
    }

    #[cfg(test)]
    mod fixture {
        //! Hosts a real shell view in-process (`IExplorerBrowser`) and drives
        //! the same capture/resolve/select code used against explorer.exe.
        //! Run with `cargo test --lib shell_explorer -- --ignored`.

        use super::*;
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{
            ExplorerBrowser, IExplorerBrowser, FOLDERSETTINGS, FVM_DETAILS, SORTCOLUMN,
            SORT_DESCENDING,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
            PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };

        fn pump_until(mut done: impl FnMut() -> bool) -> bool {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(10) {
                let mut message = MSG::default();
                // SAFETY: standard message pump on this thread.
                unsafe {
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
                if done() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }

        fn selected_child(view: &IShellView) -> Option<Vec<u8>> {
            // SAFETY: same-thread COM calls on a live view.
            unsafe {
                let folder_view: IFolderView2 = view.cast().ok()?;
                let index = folder_view.GetSelectedItem(-1).ok()?;
                let pidl = folder_view.Item(index).ok()?;
                let bytes = copy_id_list(pidl);
                CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
                bytes
            }
        }

        #[test]
        #[ignore = "hosts a real Explorer browser view"]
        fn real_shell_view_is_captured_resolved_and_selected_by_pidl() {
            let directory = tempfile::tempdir().unwrap();
            let files = ["Report.docx", "中文 笔记.txt", "zeta.md"];
            for file in files {
                std::fs::write(directory.path().join(file), b"x").unwrap();
            }
            std::fs::create_dir(directory.path().join("子目录")).unwrap();

            // SAFETY: the test thread becomes an STA for its whole duration;
            // every COM object is released before CoUninitialize.
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
                let parent = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("listrun-fixture"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    800,
                    600,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                {
                    let browser: IExplorerBrowser =
                        CoCreateInstance(&ExplorerBrowser, None, CLSCTX_INPROC_SERVER).unwrap();
                    let rect = RECT {
                        left: 0,
                        top: 0,
                        right: 800,
                        bottom: 600,
                    };
                    let settings = FOLDERSETTINGS {
                        ViewMode: FVM_DETAILS.0 as u32,
                        fFlags: 0,
                    };
                    browser.Initialize(parent, &rect, Some(&settings)).unwrap();
                    let folder_pidl = parse_path(directory.path()).unwrap();
                    browser
                        .BrowseToIDList(as_id_list(&folder_pidl), SBSP_ABSOLUTE)
                        .unwrap();
                    let mut view: Option<IShellView> = None;
                    let ready = pump_until(|| {
                        view = browser.GetCurrentView::<IShellView>().ok();
                        view.as_ref()
                            .and_then(|view| view.cast::<IFolderView2>().ok())
                            .and_then(|folder_view| folder_view.ItemCount(SVGIO_ALLVIEW).ok())
                            == Some(4)
                    });
                    assert!(ready, "shell view never listed the fixture folder");
                    let view = view.unwrap();

                    let capture = capture_view(&view).unwrap();
                    // The whole view arrives as one CIDA, not item by item.
                    let folder_view: IFolderView2 = view.cast().unwrap();
                    let (cida_parent, cida_children) = view_id_lists(&folder_view).unwrap();
                    assert!(same_id_list(&cida_parent, &capture.folder_pidl));
                    assert_eq!(cida_children, capture.children);
                    assert!(same_id_list(&capture.folder_pidl, &folder_pidl));
                    assert_eq!(
                        capture.folder_path.as_deref(),
                        Some(directory.path()),
                        "file-system folder keeps its path"
                    );
                    assert_eq!(capture.children.len(), 4);
                    assert!(!capture.truncated);

                    let (items, truncated) = resolve(
                        &capture.folder_pidl,
                        &capture.children,
                        Duration::from_secs(5),
                    )
                    .unwrap();
                    assert!(!truncated);
                    let mut real_names: Vec<&str> =
                        items.iter().map(|item| item.file_name.as_str()).collect();
                    real_names.sort_unstable();
                    assert_eq!(
                        real_names,
                        vec!["Report.docx", "zeta.md", "中文 笔记.txt", "子目录"]
                    );
                    let report = items
                        .iter()
                        .find(|item| item.file_name == "Report.docx")
                        .unwrap();
                    assert_eq!(
                        report.path.as_deref().map(Path::new),
                        Some(directory.path().join("Report.docx").as_path())
                    );
                    assert!(!report.is_folder);
                    assert!(items
                        .iter()
                        .any(|item| item.is_folder && item.file_name == "子目录"));

                    // Select by PIDL, then again after the sort order flips —
                    // view indexes change, the PIDL still finds the item (#7).
                    select_in_view(
                        &view,
                        &capture.folder_pidl,
                        std::slice::from_ref(&report.pidl),
                        false,
                    )
                    .unwrap();
                    assert!(same_id_list(&selected_child(&view).unwrap(), &report.pidl));
                    let mut columns = [SORTCOLUMN::default()];
                    folder_view.GetSortColumns(&mut columns).unwrap();
                    columns[0].direction = SORT_DESCENDING;
                    folder_view.SetSortColumns(&columns).unwrap();
                    let zeta = items
                        .iter()
                        .find(|item| item.file_name == "zeta.md")
                        .unwrap();
                    select_in_view(
                        &view,
                        &capture.folder_pidl,
                        std::slice::from_ref(&zeta.pidl),
                        false,
                    )
                    .unwrap();
                    assert!(same_id_list(&selected_child(&view).unwrap(), &zeta.pidl));

                    // A tab that moved elsewhere is detected, never guessed.
                    let elsewhere = parse_path(&std::env::temp_dir()).unwrap();
                    assert_eq!(
                        select_in_view(&view, &elsewhere, std::slice::from_ref(&zeta.pidl), false),
                        Err(ExplorerError::FolderChanged)
                    );

                    // Enter with "open" on a folder runs its default verb:
                    // the browser navigates into it.
                    let child_folder = items.iter().find(|item| item.is_folder).unwrap();
                    select_in_view(
                        &view,
                        &capture.folder_pidl,
                        std::slice::from_ref(&child_folder.pidl),
                        true,
                    )
                    .unwrap();
                    let inside = crate::shell_explorer::join_id_lists(
                        &capture.folder_pidl,
                        &child_folder.pidl,
                    );
                    let navigated = pump_until(|| {
                        browser
                            .GetCurrentView::<IShellView>()
                            .ok()
                            .and_then(|view| view.cast::<IFolderView2>().ok())
                            .and_then(|folder_view| folder_view.GetFolder::<IShellItem>().ok())
                            .and_then(|folder| id_list_of(&folder).ok())
                            .is_some_and(|pidl| same_id_list(&pidl, &inside))
                    });
                    assert!(navigated, "default verb did not open the folder");
                    let _ = browser.Destroy();
                }
                let _ = DestroyWindow(parent);
                let _: HWND = parent;
                CoUninitialize();
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{Capture, ExplorerError, FolderItem};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub fn active_folder(_frame: isize) -> Result<PathBuf, ExplorerError> {
        Err(ExplorerError::NoWindow)
    }

    pub fn capture(_frame: isize) -> Result<Capture, ExplorerError> {
        Err(ExplorerError::NoWindow)
    }

    pub fn resolve(
        _folder_pidl: &[u8],
        _children: &[Vec<u8>],
        _budget: Duration,
    ) -> Result<(Vec<FolderItem>, bool), ExplorerError> {
        Err(ExplorerError::NoWindow)
    }

    pub fn select(
        _frame: isize,
        _folder_pidl: &[u8],
        _children: &[Vec<u8>],
        _open: bool,
    ) -> Result<(), ExplorerError> {
        Err(ExplorerError::NoWindow)
    }

    pub fn navigate(_frame: isize, _folder_pidl: &[u8]) -> Result<(), ExplorerError> {
        Err(ExplorerError::NoWindow)
    }

    pub fn parse_path(_path: &Path) -> Result<Vec<u8>, ExplorerError> {
        Err(ExplorerError::VirtualFolder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(frame: isize, tab: Option<isize>) -> ShellEntry {
        ShellEntry { frame, tab }
    }

    #[test]
    fn picks_the_active_tab_among_tabs_of_the_same_frame() {
        let entries = [
            entry(10, Some(101)),
            entry(20, Some(201)),
            entry(10, Some(102)),
        ];
        assert_eq!(select_active_tab(&entries, 10, Some(102)), Ok(2));
        assert_eq!(select_active_tab(&entries, 10, Some(101)), Ok(0));
        assert_eq!(select_active_tab(&entries, 20, None), Ok(1));
    }

    #[test]
    fn never_guesses_between_several_tabs() {
        let entries = [entry(10, Some(101)), entry(10, Some(102))];
        assert_eq!(
            select_active_tab(&entries, 10, None),
            Err(ExplorerError::AmbiguousTab)
        );
        assert_eq!(
            select_active_tab(&entries, 10, Some(999)),
            Err(ExplorerError::AmbiguousTab)
        );
        assert_eq!(
            select_active_tab(&entries, 30, Some(101)),
            Err(ExplorerError::NotFound)
        );
        // A single-tab frame (Windows 10) is accepted even without a tab match.
        assert_eq!(select_active_tab(&[entry(10, None)], 10, Some(5)), Ok(0));
    }

    #[test]
    fn accepts_drive_unc_and_long_paths() {
        assert_eq!(
            usable_folder(r"C:\Users\ser\文档").unwrap(),
            PathBuf::from(r"C:\Users\ser\文档")
        );
        assert_eq!(usable_folder("D:").unwrap(), PathBuf::from(r"D:\"));
        assert_eq!(
            usable_folder(r"\\server\share\dir").unwrap(),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            usable_folder(r"\\?\C:\very\long\path").unwrap(),
            PathBuf::from(r"C:\very\long\path")
        );
        assert_eq!(
            usable_folder(r"\\?\UNC\server\share").unwrap(),
            PathBuf::from(r"\\server\share")
        );
    }

    #[test]
    fn rejects_virtual_folders() {
        for raw in [
            "",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "shell:RecycleBinFolder",
            "Libraries",
            r"\\",
        ] {
            assert_eq!(
                usable_folder(raw),
                Err(ExplorerError::VirtualFolder),
                "{raw}"
            );
        }
    }

    /// Builds an ID list from item payloads (each `SHITEMID` is `cb` + data).
    fn id_list(items: &[&[u8]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for payload in items {
            let size = (payload.len() + 2) as u16;
            bytes.extend_from_slice(&size.to_le_bytes());
            bytes.extend_from_slice(payload);
        }
        bytes.extend_from_slice(&[0, 0]);
        bytes
    }

    fn cida(parent: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
        let header = 4 + 4 * (children.len() + 1);
        let mut offsets = Vec::new();
        let mut body = Vec::new();
        for list in std::iter::once(parent).chain(children.iter().map(Vec::as_slice)) {
            offsets.push((header + body.len()) as u32);
            body.extend_from_slice(list);
        }
        let mut bytes = (children.len() as u32).to_le_bytes().to_vec();
        for offset in offsets {
            bytes.extend_from_slice(&offset.to_le_bytes());
        }
        bytes.extend_from_slice(&body);
        bytes
    }

    #[test]
    fn parses_shell_id_list_arrays() {
        let parent = id_list(&[b"C:\\", b"Work"]);
        let children = vec![id_list(&[b"a.txt"]), id_list(&[b"\xe4\xb8\xad"])];
        let (read_parent, read_children) = parse_id_list_array(&cida(&parent, &children)).unwrap();
        assert_eq!(read_parent, parent);
        assert_eq!(read_children, children);
        // The desktop is an empty ID list.
        let (desktop, none) = parse_id_list_array(&cida(&[0, 0], &[])).unwrap();
        assert_eq!((desktop, none.len()), (vec![0, 0], 0));
    }

    #[test]
    fn rejects_malformed_id_list_arrays() {
        let parent = id_list(&[b"x"]);
        let good = cida(&parent, &[id_list(&[b"y"])]);
        assert!(parse_id_list_array(&good[..good.len() - 1]).is_none());
        assert!(parse_id_list_array(&[]).is_none());
        // Count far larger than the block.
        let mut huge = good.clone();
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_id_list_array(&huge).is_none());
        // A zero-sized-but-not-terminator item (cb == 1) would loop forever.
        assert!(id_list_at(&[1, 0, 0, 0], 0).is_none());
        assert!(id_list_at(&[5, 0, 1], 0).is_none());
    }

    #[test]
    fn joins_and_splits_id_lists() {
        let parent = id_list(&[b"C:\\", b"Work"]);
        let child = id_list(&[b"Plan.docx"]);
        let absolute = join_id_lists(&parent, &child);
        assert_eq!(absolute, id_list(&[b"C:\\", b"Work", b"Plan.docx"]));
        assert_eq!(split_last_id(&absolute), Some((parent, child.clone())));
        // The desktop has no last item to split off.
        assert_eq!(split_last_id(&[0, 0]), None);
        assert_eq!(join_id_lists(&[0, 0], &child), child);
    }

    #[test]
    fn items_are_identified_by_path_or_pidl() {
        let file = FolderItem {
            pidl: vec![4, 0, 1, 2, 0, 0],
            display_name: "Plan".into(),
            file_name: "Plan.docx".into(),
            path: Some(r"C:\Work\Plan.docx".into()),
            is_folder: false,
        };
        assert_eq!(file.identity(), Identity::Path(r"c:\work\plan.docx".into()));
        let virtual_item = FolderItem { path: None, ..file };
        assert_eq!(
            virtual_item.identity(),
            Identity::Pidl(vec![4, 0, 1, 2, 0, 0])
        );
    }

    #[cfg(windows)]
    #[test]
    fn missing_explorer_window_fails_fast_without_hanging() {
        let service = ExplorerService::default();
        let started = std::time::Instant::now();
        assert_eq!(service.active_folder(0), Err(ExplorerError::NoWindow));
        assert_eq!(
            service.first_usable_folder(&[]),
            Err(ExplorerError::NoWindow)
        );
        assert_eq!(service.snapshot(0), Err(ExplorerError::NoWindow));
        assert_eq!(
            service.select(0, vec![0, 0], vec![], false),
            Err(ExplorerError::NoWindow)
        );
        assert!(started.elapsed() <= CROSS_PROCESS_TIMEOUT * 3);
    }

    #[cfg(windows)]
    #[test]
    fn local_paths_parse_to_splittable_id_lists() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("中文.txt");
        std::fs::write(&file, b"x").unwrap();
        let service = ExplorerService::default();
        let absolute = service
            .names
            .call(move || platform::parse_path(&file))
            .unwrap()
            .unwrap();
        let (parent, child) = split_last_id(&absolute).unwrap();
        assert!(parent.len() > 2 && child.len() > 2);
        assert_eq!(join_id_lists(&parent, &child), absolute);
    }
}
