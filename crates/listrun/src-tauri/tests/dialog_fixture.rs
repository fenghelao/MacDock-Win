//! Real common-dialog fixtures for `uia_dialog` and `win_context`.
//!
//! Each test opens a genuine Windows file dialog on a helper thread of this
//! process (Vista+ `IFileSaveDialog`, and a legacy hooked `GetOpenFileNameW`)
//! and drives it through the public Listrun services exactly as quick switch
//! does, verifying the outcome independently (dialog result, hook callbacks).
//!
//! They open windows, so they are `#[ignore]`d by default:
//!
//! ```text
//! cargo test --test dialog_fixture -- --ignored --test-threads=1
//! ```
//!
//! Without an interactive desktop (e.g. a service session) dialogs never
//! become visible and ignore programmatic input; the navigation tests then
//! verify the fail-open contract: `navigate` must never claim success unless
//! the dialog really navigated, and a dialog that closes is reported. Set
//! `LISTRUN_FIXTURE_INTERACTIVE=1` on a real desktop to require success.
#![cfg(windows)]

use listrun_lib::compat::{default_rules, resolve};
use listrun_lib::uia_dialog::{
    read_folder, resolve_items, same_folder, DialogError, DialogReader, DialogService,
    DialogTarget, SubmitMode, Submitted,
};
use listrun_lib::win_context::{classify, inspect_window, WindowKind};
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, CDM_GETFOLDERPATH, CDN_FOLDERCHANGE, OFN_ENABLEHOOK, OFN_EXPLORER,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::NMHDR;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetParent, GetWindowTextW,
    GetWindowThreadProcessId, IsWindow, PostMessageW, SendMessageW, IDCANCEL, WM_COMMAND,
    WM_GETTEXT, WM_NOTIFY,
};

const FILE_NAME: &str = "keep-me.txt";

fn interactive() -> bool {
    std::env::var("LISTRUN_FIXTURE_INTERACTIVE").is_ok_and(|value| value == "1")
}

fn class_of(window: HWND) -> String {
    let mut buffer = [0u16; 128];
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

fn find_dialog(title: &str) -> Option<isize> {
    struct Search {
        title: String,
        found: Option<isize>,
    }
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        let search = unsafe { &mut *(state.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if pid == unsafe { GetCurrentProcessId() } && class_of(window) == "#32770" {
            let mut buffer = [0u16; 256];
            let length = unsafe { GetWindowTextW(window, &mut buffer) };
            if String::from_utf16_lossy(&buffer[..length.max(0) as usize]) == search.title {
                search.found = Some(window.0 as isize);
                return BOOL::from(false);
            }
        }
        BOOL::from(true)
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let mut search = Search {
            title: title.to_owned(),
            found: None,
        };
        unsafe {
            let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
        }
        if let Some(found) = search.found {
            // Let the dialog finish building its view.
            std::thread::sleep(Duration::from_millis(1000));
            return Some(found);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Text of every Edit under the dialog (independent verification).
fn edit_texts(dialog: isize) -> Vec<String> {
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        let texts = unsafe { &mut *(state.0 as *mut Vec<String>) };
        if class_of(window) == "Edit" {
            let mut buffer = [0u16; 1024];
            let length = unsafe {
                SendMessageW(
                    window,
                    WM_GETTEXT,
                    Some(WPARAM(buffer.len())),
                    Some(LPARAM(buffer.as_mut_ptr() as isize)),
                )
            };
            texts.push(String::from_utf16_lossy(&buffer[..length.0 as usize]));
        }
        BOOL::from(true)
    }
    let mut texts: Vec<String> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(
            Some(HWND(dialog as *mut _)),
            Some(visit),
            LPARAM(&mut texts as *mut Vec<String> as isize),
        );
    }
    texts
}

fn alive(dialog: isize) -> bool {
    unsafe { IsWindow(Some(HWND(dialog as *mut _))) }.as_bool()
}

/// The user's file name is back (dialogs may hide the known extension).
fn shows_file_name(texts: &[String]) -> bool {
    texts
        .iter()
        .any(|text| !text.is_empty() && FILE_NAME.starts_with(text.as_str()))
}

fn cancel(dialog: isize) {
    unsafe {
        let _ = PostMessageW(
            Some(HWND(dialog as *mut _)),
            WM_COMMAND,
            WPARAM(IDCANCEL.0 as usize),
            LPARAM(0),
        );
    }
}

fn target(dialog: isize) -> DialogTarget {
    DialogTarget {
        hwnd: dialog,
        exe: "fixture.exe".into(),
        class: "#32770".into(),
        rule: resolve(&default_rules(), "fixture.exe", "#32770")
            .unwrap()
            .clone(),
    }
}

/// Outcome of `IFileDialog::Show`: `Some(path)` when the dialog accepted.
fn open_save_dialog(title: &str) -> (JoinHandle<Option<String>>, isize) {
    open_item_dialog(title, &FileSaveDialog, None)
}

/// A Vista+ dialog of class `clsid` (save or open), optionally opened on `folder`.
fn open_item_dialog(
    title: &str,
    clsid: &windows::core::GUID,
    folder: Option<PathBuf>,
) -> (JoinHandle<Option<String>>, isize) {
    let dialog_title = title.to_owned();
    let clsid = *clsid;
    let thread = std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileDialog = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER).unwrap();
        dialog.SetTitle(&HSTRING::from(dialog_title)).unwrap();
        dialog.SetFileName(&HSTRING::from(FILE_NAME)).unwrap();
        if let Some(folder) = folder {
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None).unwrap();
            dialog.SetFolder(&item).unwrap();
        }
        dialog.Show(None).ok().map(|()| {
            dialog
                .GetResult()
                .and_then(|item| item.GetDisplayName(SIGDN_FILESYSPATH))
                .map(|name| name.to_string().unwrap_or_default())
                .unwrap_or_default()
        })
    });
    let dialog = find_dialog(title).expect("file dialog did not appear");
    (thread, dialog)
}

static LEGACY_FOLDERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "system" fn legacy_hook(
    window: HWND,
    message: u32,
    _: WPARAM,
    lparam: LPARAM,
) -> usize {
    if message == WM_NOTIFY {
        let header = unsafe { &*(lparam.0 as *const NMHDR) };
        if header.code == CDN_FOLDERCHANGE {
            let mut buffer = [0u16; 1024];
            unsafe {
                let parent = GetParent(window).unwrap_or_default();
                SendMessageW(
                    parent,
                    CDM_GETFOLDERPATH,
                    Some(WPARAM(buffer.len())),
                    Some(LPARAM(buffer.as_mut_ptr() as isize)),
                );
            }
            let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
            if let Ok(mut folders) = LEGACY_FOLDERS.lock() {
                folders.push(String::from_utf16_lossy(&buffer[..end]));
            }
        }
    }
    0
}

/// Legacy Explorer-style dialog (a hook keeps the pre-Vista layout).
/// Returns `Some(path)` when the dialog accepted.
fn open_legacy_dialog(title: &str) -> (JoinHandle<Option<String>>, isize) {
    open_legacy_dialog_in(title, None)
}

fn open_legacy_dialog_in(
    title: &str,
    folder: Option<PathBuf>,
) -> (JoinHandle<Option<String>>, isize) {
    let dialog_title = title.to_owned();
    let thread = std::thread::spawn(move || unsafe {
        let title: Vec<u16> = dialog_title.encode_utf16().chain([0]).collect();
        let initial: Vec<u16> = folder
            .map(|folder| folder.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default()
            .encode_utf16()
            .chain([0])
            .collect();
        let mut file: Vec<u16> = FILE_NAME.encode_utf16().collect();
        file.resize(1024, 0);
        let mut options = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            lpstrFile: PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            lpstrTitle: PCWSTR(title.as_ptr()),
            lpstrInitialDir: if initial.len() > 1 {
                PCWSTR(initial.as_ptr())
            } else {
                PCWSTR::null()
            },
            Flags: OFN_EXPLORER | OFN_ENABLEHOOK,
            lpfnHook: Some(legacy_hook),
            ..Default::default()
        };
        GetOpenFileNameW(&mut options).as_bool().then(|| {
            let end = file.iter().position(|unit| *unit == 0).unwrap_or(0);
            String::from_utf16_lossy(&file[..end])
        })
    });
    let dialog = find_dialog(title).expect("legacy dialog did not appear");
    (thread, dialog)
}

#[test]
#[ignore = "opens real file dialogs"]
fn lists_the_items_of_real_dialogs_through_uia() {
    let folder = tempfile::tempdir().unwrap();
    let files = ["alpha report.txt", "beta.md", "中文文件.docx"];
    for name in files {
        std::fs::write(folder.path().join(name), "x").unwrap();
    }
    std::fs::create_dir(folder.path().join("gamma")).unwrap();
    let mut expected: Vec<String> = files.iter().map(|name| name.to_string()).collect();
    expected.push("gamma".into());
    expected.sort();
    let (disk, _) = read_folder(folder.path(), 100).unwrap();
    let reader = DialogReader::default();

    let read = |dialog: isize| {
        let started = Instant::now();
        let location = reader.location(dialog);
        let items = reader.items(dialog);
        let elapsed = started.elapsed();
        // Two calls, each with the hard 300 ms worker deadline.
        assert!(elapsed < Duration::from_millis(700), "{elapsed:?}");
        (location, items)
    };

    let title = format!("Listrun items open {}", std::process::id());
    let (thread, dialog) =
        open_item_dialog(&title, &FileOpenDialog, Some(folder.path().to_path_buf()));
    let (location, items) = read(dialog);
    cancel(dialog);
    assert_eq!(thread.join().unwrap(), None);
    eprintln!("modern: {location:?} {items:?}");
    let location = location.unwrap();
    let shown = location.folder.clone().expect("breadcrumb folder");
    assert!(same_folder(&shown, folder.path()), "{shown:?}");
    let items = items.unwrap();
    let resolved = resolve_items(&items.items, location.folder.as_deref(), &disk);
    let mut names: Vec<String> = resolved.iter().map(|item| item.file_name.clone()).collect();
    names.sort();
    assert_eq!(names, expected);
    assert!(resolved.iter().all(|item| item.path.is_some()));
    assert!(resolved
        .iter()
        .any(|item| item.file_name == "gamma" && item.is_folder));

    let title = format!("Listrun items legacy {}", std::process::id());
    let (thread, dialog) = open_legacy_dialog_in(&title, Some(folder.path().to_path_buf()));
    let (location, items) = read(dialog);
    cancel(dialog);
    assert_eq!(thread.join().unwrap(), None);
    eprintln!("legacy: {location:?} {items:?}");
    // The pre-Vista layout has no breadcrumb: no path, only a label.
    assert_eq!(location.unwrap().folder, None);
    let items = items.unwrap();
    let mut shown: Vec<String> = items.items.iter().map(|item| item.name.clone()).collect();
    shown.sort();
    // Names as shown; the extension may be hidden by the Explorer setting.
    for name in &expected {
        assert!(
            shown
                .iter()
                .any(|shown| name == shown || name.starts_with(&format!("{shown}."))),
            "{name} missing from {shown:?}"
        );
    }
}

#[test]
#[ignore = "opens a real file dialog"]
fn open_dialog_accepts_a_file_written_by_the_popup() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("pick me.txt");
    std::fs::write(&file, "x").unwrap();
    let title = format!("Listrun submit {}", std::process::id());
    let (thread, dialog) = open_item_dialog(&title, &FileOpenDialog, None);
    let service = DialogService::default();
    let result = service.submit_path(
        target(dialog),
        file.to_string_lossy().into_owned(),
        SubmitMode::Accept,
    );
    let still_open = alive(dialog);
    if still_open {
        cancel(dialog);
    }
    let accepted = thread.join().unwrap();
    eprintln!("submit: {result:?}; dialog accepted: {accepted:?}");
    match result {
        Ok(Submitted::Accepted) => {
            let accepted = accepted.expect("dialog closed without a result");
            assert!(same_folder(&PathBuf::from(accepted), &file));
        }
        // Headless dialogs ignore input: the path was written, nothing accepted.
        Ok(Submitted::Written) => assert!(still_open && accepted.is_none()),
        other => panic!("unexpected {other:?}"),
    }
    if interactive() {
        assert!(matches!(result, Ok(Submitted::Accepted)), "{result:?}");
    }
}

#[test]
#[ignore = "opens a real file dialog"]
fn legacy_dialog_takes_a_shown_name_through_list_selection() {
    // The pre-Vista layout has no address bar, so the popup only knows the
    // name the list shows (extension possibly hidden).
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("alpha report.txt");
    std::fs::write(&file, "x").unwrap();
    let title = format!("Listrun legacy pick {}", std::process::id());
    let (thread, dialog) = open_legacy_dialog_in(&title, Some(folder.path().to_path_buf()));
    let shown = DialogReader::default()
        .items(dialog)
        .unwrap()
        .items
        .into_iter()
        .find(|item| item.name.starts_with("alpha report"))
        .expect("item listed")
        .name;
    let result = DialogService::default().submit_path(target(dialog), shown, SubmitMode::Accept);
    let still_open = alive(dialog);
    if still_open {
        cancel(dialog);
    }
    let accepted = thread.join().unwrap();
    eprintln!("submit: {result:?}; dialog accepted: {accepted:?}");
    match result {
        Ok(Submitted::Accepted) => {
            let accepted = accepted.expect("dialog closed without a result");
            assert!(same_folder(&PathBuf::from(accepted), &file));
        }
        Ok(Submitted::Written) => assert!(still_open && accepted.is_none()),
        other => panic!("unexpected {other:?}"),
    }
    if interactive() {
        assert!(matches!(result, Ok(Submitted::Accepted)), "{result:?}");
    }
}

#[test]
#[ignore = "opens real file dialogs"]
fn probes_real_dialogs_and_classifies_them() {
    let service = DialogService::default();

    let (save_thread, save) =
        open_save_dialog(&format!("Listrun probe save {}", std::process::id()));
    let facts = inspect_window(save).unwrap();
    let probe = service.probe(target(save));
    cancel(save);
    assert_eq!(save_thread.join().unwrap(), None);
    assert!(facts.own_process);
    assert!(facts.has_dui_view && facts.has_shell_view, "{facts:?}");
    let external = listrun_lib::win_context::WindowFacts {
        own_process: false,
        ..facts
    };
    assert_eq!(classify(&external, None), WindowKind::CommonItemDialog);
    let probe = probe.unwrap();
    assert_eq!(probe.chosen.as_deref(), Some("1001"), "{probe:?}");
    assert!(probe.has_breadcrumb);

    let (legacy_thread, legacy) =
        open_legacy_dialog(&format!("Listrun probe legacy {}", std::process::id()));
    let facts = inspect_window(legacy).unwrap();
    let probe = service.probe(target(legacy));
    cancel(legacy);
    assert_eq!(legacy_thread.join().unwrap(), None);
    assert!(!facts.has_dui_view && facts.has_shell_view, "{facts:?}");
    let external = listrun_lib::win_context::WindowFacts {
        own_process: false,
        ..facts
    };
    assert_eq!(classify(&external, None), WindowKind::LegacyDialog);
    let probe = probe.unwrap();
    assert_eq!(probe.chosen.as_deref(), Some("1148"), "{probe:?}");
    assert!(!probe.has_breadcrumb);
    // Probing is side-effect free: nothing was cached or written.
    assert_eq!(service.cached_shapes(), 0);
}

#[test]
#[ignore = "opens a real file dialog"]
fn common_item_dialog_success_is_never_claimed_without_navigation() {
    let folder = tempfile::tempdir().unwrap();
    let (thread, dialog) = open_save_dialog(&format!("Listrun save {}", std::process::id()));
    let service = DialogService::default();
    let result = service.navigate(target(dialog), folder.path());
    let still_open = alive(dialog);
    let shown = service.current_folder(dialog);
    let texts = if still_open {
        edit_texts(dialog)
    } else {
        Vec::new()
    };
    if still_open {
        cancel(dialog);
    }
    let accepted = thread.join().unwrap();
    eprintln!("navigate: {result:?}; dialog accepted: {accepted:?}");

    match &result {
        Ok(report) => {
            assert!(
                still_open && accepted.is_none(),
                "claimed success but dialog closed"
            );
            let shown = shown.expect("breadcrumb unreadable after navigation");
            assert!(same_folder(&shown, folder.path()), "{shown:?}");
            assert!(report.restored_file_name);
            assert!(shows_file_name(&texts), "{texts:?}");
        }
        Err(DialogError::Closed) => assert!(!still_open && accepted.is_some()),
        Err(DialogError::NotNavigated) => {
            assert!(still_open);
            // Fail-open: our path must not be left behind.
            let ours = folder.path().to_string_lossy().into_owned();
            assert!(!texts.contains(&ours), "{texts:?}");
        }
        Err(other) => panic!("unexpected error {other:?}"),
    }
    if interactive() {
        assert!(result.is_ok(), "{result:?} accepted={accepted:?}");
    }
}

#[test]
#[ignore = "opens a real file dialog"]
fn legacy_dialog_success_is_never_claimed_without_navigation() {
    let folder = tempfile::tempdir().unwrap();
    let (thread, dialog) = open_legacy_dialog(&format!("Listrun legacy {}", std::process::id()));
    let service = DialogService::default();
    let result = service.navigate(target(dialog), folder.path());
    let reached = LEGACY_FOLDERS
        .lock()
        .unwrap()
        .iter()
        .any(|seen| same_folder(&PathBuf::from(seen), folder.path()));
    let still_open = alive(dialog);
    let texts = if still_open {
        edit_texts(dialog)
    } else {
        Vec::new()
    };
    if still_open {
        cancel(dialog);
    }
    let accepted = thread.join().unwrap();
    eprintln!("navigate: {result:?}; dialog accepted: {accepted:?}");

    match &result {
        Ok(_) => {
            assert!(
                still_open && accepted.is_none(),
                "claimed success but dialog closed"
            );
            assert!(reached, "dialog never reported the target folder");
            assert!(shows_file_name(&texts), "{texts:?}");
        }
        Err(DialogError::Closed) => assert!(!still_open && accepted.is_some()),
        Err(DialogError::NotNavigated) => assert!(still_open && !reached),
        Err(other) => panic!("unexpected error {other:?}"),
    }
    if interactive() {
        assert!(result.is_ok(), "{result:?} accepted={accepted:?}");
    }
}

/// First descendant of `parent` with window class `class`.
fn descendant(parent: isize, class: &str) -> Option<isize> {
    struct Search {
        class: String,
        found: Option<isize>,
    }
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        let search = unsafe { &mut *(state.0 as *mut Search) };
        if class_of(window) == search.class {
            search.found = Some(window.0 as isize);
            return BOOL::from(false);
        }
        BOOL::from(true)
    }
    let mut search = Search {
        class: class.to_owned(),
        found: None,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(HWND(parent as *mut _)),
            Some(visit),
            LPARAM(&mut search as *mut Search as isize),
        );
    }
    search.found
}

/// M4.3 gate facts read from a genuine Open dialog: the file-name box that
/// has the focus when the dialog opens is text input (typing there never
/// opens the popup); the items view is a list without a caret (typing there
/// may); the IME query answers within its bound instead of hanging.
#[test]
#[ignore]
fn type_trigger_gate_reads_real_dialog_focus() {
    use listrun_lib::ime_guard::{
        classify_focus, focus_state, ime_state_of, verdict, Blocked, FocusKind, GateFacts,
        ImeState, IME_QUERY_TIMEOUT_MS,
    };
    use windows::Win32::UI::WindowsAndMessaging::WM_NEXTDLGCTL;
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("alpha.txt"), b"a").unwrap();
    let (thread, dialog) = open_item_dialog(
        "Listrun M4.3 gate",
        &FileOpenDialog,
        Some(folder.path().to_path_buf()),
    );
    let facts = |focus: FocusKind, caret: bool, menu: bool| GateFacts {
        target: true,
        ime: ImeState::Closed,
        candidate_visible: false,
        focus,
        caret,
        menu,
    };

    let initial = focus_state(dialog).expect("the dialog thread has GUI info");
    let initial_class = class_of(HWND(initial.focus as *mut _));
    println!(
        "initial focus: {initial_class} caret={} menu={}",
        initial.caret, initial.menu
    );
    if initial.focus != 0 {
        let kind = classify_focus(None, &initial_class);
        if initial_class == "Edit" {
            assert_eq!(kind, FocusKind::TextInput);
            assert_eq!(
                verdict(&facts(kind, initial.caret, initial.menu)),
                Err(if initial.caret {
                    Blocked::Caret
                } else {
                    Blocked::TextFocus
                })
            );
        }
    }

    let started = Instant::now();
    let ime = ime_state_of(if initial.focus != 0 {
        initial.focus
    } else {
        dialog
    });
    println!("ime state: {ime:?} in {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_millis(u64::from(3 * IME_QUERY_TIMEOUT_MS) + 200));

    // Move the dialog's focus to its items view (a DirectUI list).
    let view = descendant(dialog, "SHELLDLL_DefView")
        .and_then(|defview| descendant(defview, "DirectUIHWND"))
        .expect("the dialog has an items view");
    unsafe {
        SendMessageW(
            HWND(dialog as *mut _),
            WM_NEXTDLGCTL,
            Some(WPARAM(view as usize)),
            Some(LPARAM(1)),
        );
    }
    std::thread::sleep(Duration::from_millis(300));
    let moved = focus_state(dialog).expect("the dialog thread has GUI info");
    println!(
        "after WM_NEXTDLGCTL: {} caret={} menu={}",
        class_of(HWND(moved.focus as *mut _)),
        moved.caret,
        moved.menu
    );
    if moved.focus == view {
        assert!(!moved.caret, "a list view shows no caret");
        let kind = classify_focus(None, "DirectUIHWND");
        assert_eq!(verdict(&facts(kind, moved.caret, moved.menu)), Ok(()));
    } else {
        assert!(
            !interactive(),
            "focus should reach the items view on a desktop"
        );
    }

    cancel(dialog);
    let _ = thread.join();
}
