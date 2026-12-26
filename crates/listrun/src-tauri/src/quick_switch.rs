//! Quick switch: push the Explorer folder into a file dialog, open a dialog's
//! folder in Explorer, and offer recent folders.
//!
//! The engine only orchestrates; every OS touch goes through [`Backend`] so
//! the real policy (what happens for which window, how failures degrade) is
//! testable without a desktop. Failures always fail open: the dialog is left
//! as the user had it, the path is copied to the clipboard *on purpose* (and
//! the user is told so), and nothing is logged beyond error kinds — never
//! paths or window titles.

use crate::compat::{Rule, Support};
use crate::config::IntegrationSettings;
use crate::db::RecentFolder;
use crate::shell_explorer::ExplorerError;
use crate::uia_dialog::{DialogError, DialogTarget};
use crate::win_context::{ForegroundContext, WindowKind};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub const RECENT_LIMIT: usize = 20;

/// OS services the engine depends on.
pub trait Backend: Send + Sync {
    fn foreground(&self) -> Option<ForegroundContext>;
    fn describe(&self, hwnd: isize) -> Option<ForegroundContext>;
    fn explorer_windows(&self) -> Vec<isize>;
    fn explorer_folder(&self, frames: &[isize]) -> Result<PathBuf, ExplorerError>;
    fn rule(&self, exe: &str, class: &str) -> Option<Rule>;
    fn navigate_dialog(&self, target: DialogTarget, folder: &Path) -> Result<(), DialogError>;
    fn dialog_folder(&self, hwnd: isize) -> Result<PathBuf, DialogError>;
    fn open_in_explorer(&self, folder: &Path) -> bool;
    fn copy_text(&self, text: &str) -> bool;
    fn restore_foreground(&self, hwnd: isize);
    fn is_dir(&self, path: &Path) -> bool;
    fn record_folder(&self, folder: &Path);
    fn recent_folders(&self, limit: usize) -> Vec<RecentFolder>;
}

/// Why an action could not complete as intended.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Degrade {
    /// Target runs elevated; UIPI blocks our input.
    Elevated,
    NoExplorer,
    VirtualFolder,
    AmbiguousTab,
    DialogFailed,
    DialogClosed,
    NoDialogFolder,
    NotADialog,
    Timeout,
    ExplorerLaunchFailed,
}

/// Where a folder picked from the recent list goes.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecentTarget {
    Dialog { hwnd: isize },
    Explorer,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Navigated {
        folder: PathBuf,
    },
    OpenedInExplorer {
        folder: PathBuf,
    },
    ShowRecent {
        target: RecentTarget,
        folders: Vec<RecentFolder>,
    },
    Degraded {
        reason: Degrade,
        folder: Option<PathBuf>,
        copied: bool,
    },
    /// Deliberate silent no-op (feature off, unsupported toolkit, busy...).
    Ignored {
        reason: &'static str,
    },
}

impl Outcome {
    /// User-facing notice; successes and silent no-ops have none.
    pub fn notice(&self) -> Option<String> {
        let Outcome::Degraded {
            reason,
            folder,
            copied,
        } = self
        else {
            return None;
        };
        let base = match reason {
            Degrade::Elevated => "目标窗口以管理员权限运行，Listrun 无法自动切换",
            Degrade::NoExplorer => "没有打开的资源管理器窗口",
            Degrade::VirtualFolder => "资源管理器当前位置不是文件系统目录",
            Degrade::AmbiguousTab => "无法确定资源管理器的活动标签页",
            Degrade::DialogFailed => "无法写入文件对话框",
            Degrade::DialogClosed => "文件对话框已关闭",
            Degrade::NoDialogFolder => "无法读取文件对话框的当前目录",
            Degrade::NotADialog => "反向切换仅在文件打开/保存对话框中可用",
            Degrade::Timeout => "目标程序无响应，已放弃切换",
            Degrade::ExplorerLaunchFailed => "无法打开资源管理器",
        };
        Some(match (folder, copied) {
            (Some(_), true) => format!("{base}；路径已复制到剪贴板，可手动粘贴"),
            _ => base.to_owned(),
        })
    }
}

fn explorer_degrade(error: &ExplorerError) -> Degrade {
    match error {
        ExplorerError::NoWindow | ExplorerError::NotFound => Degrade::NoExplorer,
        ExplorerError::VirtualFolder => Degrade::VirtualFolder,
        ExplorerError::AmbiguousTab => Degrade::AmbiguousTab,
        ExplorerError::Com(_)
        | ExplorerError::FolderChanged
        | ExplorerError::NotSelected
        | ExplorerError::AccessDenied => Degrade::NoExplorer,
        ExplorerError::Worker(_) => Degrade::Timeout,
    }
}

fn dialog_degrade(error: &DialogError) -> Degrade {
    match error {
        DialogError::Closed | DialogError::Gone => Degrade::DialogClosed,
        DialogError::NoFolder => Degrade::NoDialogFolder,
        DialogError::Worker(_) => Degrade::Timeout,
        DialogError::NoEdit
        | DialogError::NoItemsView
        | DialogError::WriteFailed
        | DialogError::SubmitFailed
        | DialogError::NotNavigated => Degrade::DialogFailed,
    }
}

/// Clears the in-flight flag even if an action panics.
struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub struct QuickSwitch<B: Backend> {
    backend: B,
    settings: Mutex<IntegrationSettings>,
    busy: AtomicBool,
    pending: Mutex<Option<RecentTarget>>,
}

impl<B: Backend> QuickSwitch<B> {
    pub fn new(backend: B, settings: IntegrationSettings) -> Self {
        Self {
            backend,
            settings: Mutex::new(settings),
            busy: AtomicBool::new(false),
            pending: Mutex::new(None),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn apply_settings(&self, settings: IntegrationSettings) {
        *lock(&self.settings) = settings;
    }

    fn settings(&self) -> IntegrationSettings {
        lock(&self.settings).clone()
    }

    fn begin(&self) -> Option<Busy<'_>> {
        self.busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Busy(&self.busy))
    }

    /// Hotkey: Explorer folder → foreground file dialog (or the recent list).
    pub fn quick_switch(&self) -> Outcome {
        let settings = self.settings();
        if !settings.enabled || !settings.quick_switch {
            return Outcome::Ignored { reason: "disabled" };
        }
        let Some(_busy) = self.begin() else {
            return Outcome::Ignored { reason: "busy" };
        };
        let Some(context) = self.backend.foreground() else {
            return Outcome::Ignored {
                reason: "no_foreground",
            };
        };
        match context.kind {
            WindowKind::LegacyDialog | WindowKind::CommonItemDialog => {
                self.switch_dialog(&context, &settings)
            }
            WindowKind::Explorer | WindowKind::Other => {
                self.recent_or(&settings, RecentTarget::Explorer, "not_a_dialog")
            }
            WindowKind::Incompatible | WindowKind::Own => Outcome::Ignored {
                reason: "unsupported_window",
            },
        }
    }

    fn switch_dialog(&self, dialog: &ForegroundContext, settings: &IntegrationSettings) -> Outcome {
        let frames = self.backend.explorer_windows();
        if frames.is_empty() {
            return self.recent_or(
                settings,
                RecentTarget::Dialog { hwnd: dialog.hwnd },
                "no_explorer",
            );
        }
        let folder = match self.backend.explorer_folder(&frames) {
            Ok(folder) => folder,
            Err(error) => {
                tracing::info!(error = %error, "quick switch: no Explorer folder");
                return Outcome::Degraded {
                    reason: explorer_degrade(&error),
                    folder: None,
                    copied: false,
                };
            }
        };
        self.navigate(dialog, folder)
    }

    /// Navigates `dialog` to `folder`, degrading to copy + notice.
    fn navigate(&self, dialog: &ForegroundContext, folder: PathBuf) -> Outcome {
        if dialog.uipi_blocked {
            return self.degrade_with_copy(Degrade::Elevated, folder);
        }
        let rule = self.backend.rule(&dialog.exe_name, &dialog.class_name);
        let Some(rule) = rule.filter(|rule| rule.support == Support::Supported) else {
            return Outcome::Ignored {
                reason: "unsupported_window",
            };
        };
        let target = DialogTarget {
            hwnd: dialog.hwnd,
            exe: dialog.exe_name.clone(),
            class: dialog.class_name.clone(),
            rule,
        };
        match self.backend.navigate_dialog(target, &folder) {
            Ok(()) => {
                self.backend.record_folder(&folder);
                Outcome::Navigated { folder }
            }
            Err(error) => {
                tracing::info!(error = %error, "quick switch: dialog navigation failed");
                self.degrade_with_copy(dialog_degrade(&error), folder)
            }
        }
    }

    fn degrade_with_copy(&self, reason: Degrade, folder: PathBuf) -> Outcome {
        let copied = self.backend.copy_text(&folder.to_string_lossy());
        Outcome::Degraded {
            reason,
            folder: Some(folder),
            copied,
        }
    }

    fn recent_or(
        &self,
        settings: &IntegrationSettings,
        target: RecentTarget,
        reason: &'static str,
    ) -> Outcome {
        if !settings.recent_folders {
            return Outcome::Ignored { reason };
        }
        *lock(&self.pending) = Some(target.clone());
        Outcome::ShowRecent {
            target,
            folders: self.recent_folders(),
        }
    }

    /// Hotkey: the foreground dialog's folder → a new Explorer window.
    pub fn reverse_switch(&self) -> Outcome {
        let settings = self.settings();
        if !settings.enabled || !settings.reverse_switch {
            return Outcome::Ignored { reason: "disabled" };
        }
        let Some(_busy) = self.begin() else {
            return Outcome::Ignored { reason: "busy" };
        };
        let Some(context) = self.backend.foreground() else {
            return Outcome::Ignored {
                reason: "no_foreground",
            };
        };
        if !context.kind.is_file_dialog() {
            return match context.kind {
                WindowKind::Incompatible | WindowKind::Own => Outcome::Ignored {
                    reason: "unsupported_window",
                },
                _ => Outcome::Degraded {
                    reason: Degrade::NotADialog,
                    folder: None,
                    copied: false,
                },
            };
        }
        match self.backend.dialog_folder(context.hwnd) {
            Ok(folder) => self.open_in_explorer(folder),
            Err(error) => Outcome::Degraded {
                reason: if context.uipi_blocked {
                    Degrade::Elevated
                } else {
                    dialog_degrade(&error)
                },
                folder: None,
                copied: false,
            },
        }
    }

    fn open_in_explorer(&self, folder: PathBuf) -> Outcome {
        if self.backend.open_in_explorer(&folder) {
            self.backend.record_folder(&folder);
            Outcome::OpenedInExplorer { folder }
        } else {
            self.degrade_with_copy(Degrade::ExplorerLaunchFailed, folder)
        }
    }

    /// Existing recent folders, most recent first.
    pub fn recent_folders(&self) -> Vec<RecentFolder> {
        self.backend
            .recent_folders(RECENT_LIMIT * 2)
            .into_iter()
            .filter(|folder| self.backend.is_dir(Path::new(&folder.path)))
            .take(RECENT_LIMIT)
            .collect()
    }

    /// A folder was picked from the recent list shown for the pending target.
    pub fn open_recent(&self, folder: &Path) -> Outcome {
        let settings = self.settings();
        if !settings.enabled || !settings.recent_folders {
            return Outcome::Ignored { reason: "disabled" };
        }
        let Some(_busy) = self.begin() else {
            return Outcome::Ignored { reason: "busy" };
        };
        let target = lock(&self.pending).take();
        let folder = folder.to_path_buf();
        if !self.backend.is_dir(&folder) {
            return Outcome::Ignored {
                reason: "missing_folder",
            };
        }
        match target {
            Some(RecentTarget::Dialog { hwnd }) => {
                let Some(dialog) = self
                    .backend
                    .describe(hwnd)
                    .filter(|dialog| dialog.kind.is_file_dialog())
                else {
                    return self.degrade_with_copy(Degrade::DialogClosed, folder);
                };
                // Our popup had the focus; hand it back before typing.
                self.backend.restore_foreground(hwnd);
                self.navigate(&dialog, folder)
            }
            Some(RecentTarget::Explorer) | None => self.open_in_explorer(folder),
        }
    }

    /// The recent list was dismissed without a choice.
    pub fn cancel_recent(&self) -> Option<isize> {
        match lock(&self.pending).take() {
            Some(RecentTarget::Dialog { hwnd }) => {
                self.backend.restore_foreground(hwnd);
                Some(hwnd)
            }
            _ => None,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::default_rules;
    use crate::sta_worker::WorkerError;
    use std::sync::atomic::AtomicUsize;

    /// Scriptable OS stand-in recording every side effect.
    #[derive(Default)]
    struct FakeOs {
        foreground: Mutex<Option<ForegroundContext>>,
        explorers: Vec<isize>,
        explorer_folder: Option<Result<PathBuf, ExplorerError>>,
        navigate_result: Option<Result<(), DialogError>>,
        dialog_folder: Option<Result<PathBuf, DialogError>>,
        explorer_launch_fails: bool,
        missing: Vec<PathBuf>,
        recent: Vec<RecentFolder>,
        navigations: Mutex<Vec<(DialogTarget, PathBuf)>>,
        copied: Mutex<Vec<String>>,
        opened: Mutex<Vec<PathBuf>>,
        recorded: Mutex<Vec<PathBuf>>,
        foreground_restored: Mutex<Vec<isize>>,
        navigate_calls: AtomicUsize,
    }

    impl Backend for FakeOs {
        fn foreground(&self) -> Option<ForegroundContext> {
            self.foreground.lock().unwrap().clone()
        }
        fn describe(&self, hwnd: isize) -> Option<ForegroundContext> {
            self.foreground().filter(|context| context.hwnd == hwnd)
        }
        fn explorer_windows(&self) -> Vec<isize> {
            self.explorers.clone()
        }
        fn explorer_folder(&self, _frames: &[isize]) -> Result<PathBuf, ExplorerError> {
            self.explorer_folder
                .clone()
                .unwrap_or(Err(ExplorerError::NoWindow))
        }
        fn rule(&self, exe: &str, class: &str) -> Option<Rule> {
            crate::compat::resolve(&default_rules(), exe, class).cloned()
        }
        fn navigate_dialog(&self, target: DialogTarget, folder: &Path) -> Result<(), DialogError> {
            self.navigate_calls.fetch_add(1, Ordering::SeqCst);
            self.navigations
                .lock()
                .unwrap()
                .push((target, folder.to_path_buf()));
            self.navigate_result.clone().unwrap_or(Ok(()))
        }
        fn dialog_folder(&self, _hwnd: isize) -> Result<PathBuf, DialogError> {
            self.dialog_folder
                .clone()
                .unwrap_or(Err(DialogError::NoFolder))
        }
        fn open_in_explorer(&self, folder: &Path) -> bool {
            self.opened.lock().unwrap().push(folder.to_path_buf());
            !self.explorer_launch_fails
        }
        fn copy_text(&self, text: &str) -> bool {
            self.copied.lock().unwrap().push(text.to_owned());
            true
        }
        fn restore_foreground(&self, hwnd: isize) {
            self.foreground_restored.lock().unwrap().push(hwnd);
        }
        fn is_dir(&self, path: &Path) -> bool {
            !self.missing.iter().any(|missing| missing == path)
        }
        fn record_folder(&self, folder: &Path) {
            self.recorded.lock().unwrap().push(folder.to_path_buf());
        }
        fn recent_folders(&self, limit: usize) -> Vec<RecentFolder> {
            self.recent.iter().take(limit).cloned().collect()
        }
    }

    fn window(kind: WindowKind) -> ForegroundContext {
        ForegroundContext {
            hwnd: 42,
            kind,
            class_name: match kind {
                WindowKind::Explorer => "CabinetWClass".into(),
                WindowKind::Incompatible => "Qt5QWindowIcon".into(),
                _ => "#32770".into(),
            },
            exe_name: "notepad.exe".into(),
            uipi_blocked: false,
        }
    }

    fn recent(path: &str) -> RecentFolder {
        RecentFolder {
            path: path.into(),
            open_count: 1,
            last_opened_at: "2026-09-29 10:00:00".into(),
        }
    }

    fn engine(os: FakeOs, foreground: Option<ForegroundContext>) -> QuickSwitch<FakeOs> {
        *os.foreground.lock().unwrap() = foreground;
        QuickSwitch::new(os, IntegrationSettings::default())
    }

    #[test]
    fn pushes_the_explorer_folder_into_the_foreground_dialog() {
        let os = FakeOs {
            explorers: vec![7],
            explorer_folder: Some(Ok(PathBuf::from(r"C:\Work"))),
            ..Default::default()
        };
        let quick = engine(os, Some(window(WindowKind::CommonItemDialog)));
        assert_eq!(
            quick.quick_switch(),
            Outcome::Navigated {
                folder: PathBuf::from(r"C:\Work")
            }
        );
        let navigations = quick.backend().navigations.lock().unwrap();
        let (target, folder) = &navigations[0];
        assert_eq!((target.hwnd, folder.as_path()), (42, Path::new(r"C:\Work")));
        assert_eq!(target.rule.anchors[0], "1148");
        assert_eq!(
            *quick.backend().recorded.lock().unwrap(),
            vec![folder.clone()]
        );
        assert!(quick.backend().copied.lock().unwrap().is_empty());
    }

    #[test]
    fn failed_navigation_copies_the_path_and_explains() {
        let os = FakeOs {
            explorers: vec![7],
            explorer_folder: Some(Ok(PathBuf::from(r"C:\Work"))),
            navigate_result: Some(Err(DialogError::NotNavigated)),
            ..Default::default()
        };
        let quick = engine(os, Some(window(WindowKind::LegacyDialog)));
        let outcome = quick.quick_switch();
        assert_eq!(
            outcome,
            Outcome::Degraded {
                reason: Degrade::DialogFailed,
                folder: Some(PathBuf::from(r"C:\Work")),
                copied: true
            }
        );
        assert!(outcome.notice().unwrap().contains("已复制"));
        assert_eq!(*quick.backend().copied.lock().unwrap(), vec![r"C:\Work"]);
        assert!(quick.backend().recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn elevated_dialogs_are_never_touched_and_degrade_loudly() {
        let mut dialog = window(WindowKind::CommonItemDialog);
        dialog.uipi_blocked = true;
        let os = FakeOs {
            explorers: vec![7],
            explorer_folder: Some(Ok(PathBuf::from(r"D:\Data"))),
            ..Default::default()
        };
        let quick = engine(os, Some(dialog));
        let outcome = quick.quick_switch();
        assert!(matches!(
            outcome,
            Outcome::Degraded {
                reason: Degrade::Elevated,
                copied: true,
                ..
            }
        ));
        assert!(outcome.notice().unwrap().contains("管理员"));
        assert_eq!(quick.backend().navigate_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn explorer_problems_degrade_without_touching_the_dialog() {
        for (error, reason) in [
            (ExplorerError::VirtualFolder, Degrade::VirtualFolder),
            (ExplorerError::AmbiguousTab, Degrade::AmbiguousTab),
            (
                ExplorerError::Worker(WorkerError::Timeout),
                Degrade::Timeout,
            ),
        ] {
            let os = FakeOs {
                explorers: vec![7],
                explorer_folder: Some(Err(error)),
                ..Default::default()
            };
            let quick = engine(os, Some(window(WindowKind::CommonItemDialog)));
            assert_eq!(
                quick.quick_switch(),
                Outcome::Degraded {
                    reason,
                    folder: None,
                    copied: false
                }
            );
            assert_eq!(quick.backend().navigate_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn without_explorer_the_recent_list_targets_the_dialog() {
        let os = FakeOs {
            recent: vec![recent(r"C:\Gone"), recent(r"C:\Work")],
            missing: vec![PathBuf::from(r"C:\Gone"), PathBuf::from(r"C:\Deleted")],
            ..Default::default()
        };
        let quick = engine(os, Some(window(WindowKind::CommonItemDialog)));
        let outcome = quick.quick_switch();
        assert_eq!(
            outcome,
            Outcome::ShowRecent {
                target: RecentTarget::Dialog { hwnd: 42 },
                folders: vec![recent(r"C:\Work")]
            }
        );
        // Picking a folder hands focus back to the dialog, then navigates it.
        assert_eq!(
            quick.open_recent(Path::new(r"C:\Work")),
            Outcome::Navigated {
                folder: PathBuf::from(r"C:\Work")
            }
        );
        assert_eq!(
            *quick.backend().foreground_restored.lock().unwrap(),
            vec![42]
        );
        // The pending target is consumed; a stale pick opens Explorer instead.
        assert!(matches!(
            quick.open_recent(Path::new(r"C:\Work")),
            Outcome::OpenedInExplorer { .. }
        ));
        assert_eq!(
            quick.open_recent(Path::new(r"C:\Deleted")),
            Outcome::Ignored {
                reason: "missing_folder"
            }
        );
    }

    #[test]
    fn recent_pick_for_a_closed_dialog_copies_instead() {
        let quick = engine(FakeOs::default(), Some(window(WindowKind::LegacyDialog)));
        assert!(matches!(quick.quick_switch(), Outcome::ShowRecent { .. }));
        *quick.backend().foreground.lock().unwrap() = None;
        assert!(matches!(
            quick.open_recent(Path::new(r"C:\Work")),
            Outcome::Degraded {
                reason: Degrade::DialogClosed,
                copied: true,
                ..
            }
        ));
    }

    #[test]
    fn outside_dialogs_the_hotkey_shows_recent_folders_for_explorer() {
        let quick = engine(FakeOs::default(), Some(window(WindowKind::Explorer)));
        assert!(matches!(
            quick.quick_switch(),
            Outcome::ShowRecent {
                target: RecentTarget::Explorer,
                ..
            }
        ));
        assert_eq!(quick.cancel_recent(), None);
        let quick = engine(FakeOs::default(), Some(window(WindowKind::Incompatible)));
        assert_eq!(
            quick.quick_switch(),
            Outcome::Ignored {
                reason: "unsupported_window"
            }
        );
    }

    #[test]
    fn reverse_switch_opens_the_dialog_folder_in_explorer() {
        let os = FakeOs {
            dialog_folder: Some(Ok(PathBuf::from(r"C:\Downloads"))),
            ..Default::default()
        };
        let quick = engine(os, Some(window(WindowKind::CommonItemDialog)));
        assert_eq!(
            quick.reverse_switch(),
            Outcome::OpenedInExplorer {
                folder: PathBuf::from(r"C:\Downloads")
            }
        );
        assert_eq!(
            *quick.backend().opened.lock().unwrap(),
            vec![PathBuf::from(r"C:\Downloads")]
        );

        let quick = engine(FakeOs::default(), Some(window(WindowKind::LegacyDialog)));
        assert!(matches!(
            quick.reverse_switch(),
            Outcome::Degraded {
                reason: Degrade::NoDialogFolder,
                ..
            }
        ));
        let quick = engine(FakeOs::default(), Some(window(WindowKind::Other)));
        let outcome = quick.reverse_switch();
        assert!(outcome.notice().unwrap().contains("对话框"));
    }

    #[test]
    fn switches_respect_master_and_per_feature_toggles() {
        let os = FakeOs {
            explorers: vec![7],
            explorer_folder: Some(Ok(PathBuf::from(r"C:\Work"))),
            ..Default::default()
        };
        let quick = engine(os, Some(window(WindowKind::CommonItemDialog)));
        quick.apply_settings(IntegrationSettings {
            enabled: false,
            ..Default::default()
        });
        assert_eq!(
            quick.quick_switch(),
            Outcome::Ignored { reason: "disabled" }
        );
        assert_eq!(
            quick.reverse_switch(),
            Outcome::Ignored { reason: "disabled" }
        );
        quick.apply_settings(IntegrationSettings {
            recent_folders: false,
            ..Default::default()
        });
        *quick.backend().foreground.lock().unwrap() = Some(window(WindowKind::Explorer));
        assert_eq!(
            quick.quick_switch(),
            Outcome::Ignored {
                reason: "not_a_dialog"
            }
        );
        assert_eq!(quick.backend().navigate_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_second_trigger_while_busy_is_ignored() {
        let quick = engine(FakeOs::default(), Some(window(WindowKind::Other)));
        let _held = quick.begin().unwrap();
        assert_eq!(quick.quick_switch(), Outcome::Ignored { reason: "busy" });
        drop(_held);
        assert!(matches!(quick.quick_switch(), Outcome::ShowRecent { .. }));
    }
}
