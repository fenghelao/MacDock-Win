use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

use seelen_core::system_state::FolderType;

use crate::error::Result;

/// OS contract of the user folders module.
pub trait UserFoldersSystem: Sized + Send + Sync {
    /// Builds the native struct. Never fails: no OS calls here, resources are acquired in `init`.
    fn create() -> Self;

    /// Starts watching the given folders, reporting their changes through `on_event`.
    /// Watching is best effort: a folder that can't be watched is logged and skipped.
    /// Called once; the watchers live as long as `self`.
    fn init<F>(&mut self, folders: &[(FolderType, PathBuf)], on_event: F) -> Result<()>
    where
        F: Fn(UserFoldersEvent) + Send + Sync + 'static;

    /// Where the folder lives on this system, if it has one.
    fn folder_path(&self, folder: FolderType) -> Option<PathBuf>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserFoldersEvent {
    FolderChanged { folder: FolderType },
}

/// How deep a folder is scanned: Recent is a flat folder of shortcuts, others are scanned up to
/// 5 levels deep to avoid exploding on large/deep folder trees.
pub fn max_scan_depth(folder: FolderType) -> usize {
    match folder {
        FolderType::Recent => 1,
        _ => 5,
    }
}

/// Returns true if the entry should be excluded from the file list.
/// When applied to a directory, returning true prunes its entire subtree.
pub fn is_ignored_entry(path: &Path) -> bool {
    static IGNORED: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
        HashSet::from([
            // Dev artifact directories
            "node_modules",
            "target",
            "dist",
            "build",
            "out",
            "__pycache__",
            "venv",
            ".venv",
            "env",
            "vendor",
            // VCS
            ".git",
            ".svn",
            ".hg",
            // IDE/editor
            ".idea",
            ".vscode",
            ".next",
            // Cache
            ".cache",
            "cache",
            "Cache",
            // Chat / cloud / remote / AI / temp noise
            "WeChat Files",
            "xwechat_files",
            "WXWork",
            "Tencent Files",
            "AweSun Files",
            "BaiduNetdiskTmp",
            "Temp",
            "tmp",
            ".claude",
            ".codex",
            ".gemini",
            // Windows system
            "$RECYCLE.BIN",
            "System Volume Information",
            "WindowsApps",
            "MicrosoftEdgeBackups",
        ])
    });

    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| IGNORED.contains(name))
}

pub fn is_ignored_file(path: &Path) -> bool {
    static IGNORED: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
        HashSet::from([
            // Temp / backup
            "ini",
            "dat",
            "bak",
            "tmp",
            "temp",
            "old",
            "swp",
            "save",
            // Crash / memory dumps
            "dmp",
            "blk",
            // In-progress downloads
            "download",
            "crdownload",
            "part",
            // Lock / pid files
            "lock",
            "pid",
            // Log files
            "log",
            // Database / cache files
            "db",
            "sqlite",
            "sqlite3",
            "ldb",
            // Build artifacts
            "obj",
            "pdb",
            "ilk",
            "exp",
            "iobj",
            "ipdb",
            // Windows shortcut noise (internet shortcuts, not file shortcuts)
            "url",
            // System / driver files
            "dll",
            "sys",
            "lib",
            "cat",
            "inf",
            "winmd",
            // Certificates & keys
            "pfx",
            "pem",
            "crl",
            "p7b",
            // Checksums
            "sha512",
            "sha256",
            "sha1",
            "md5",
            // Game / engine packages
            "pak",
            "pck",
            "vdf",
            // iTunes library metadata
            "itdb",
            "itl",
            // Compiled shader cache
            "fxo",
            // Numbered / no-semantic extension (autotools, Python dist)
            "0",
            "1",
            "2",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "9",
            // Obscure image formats (raw scientific / legacy)
            "pbm",
            "pgm",
            "ppm",
            "ras",
            "sgi",
            "xbm",
            "xpm",
            // Obscure / legacy audio formats
            "8svx",
            "hcom",
            "sndt",
            "voc",
            "spx",
            "aifc",
        ])
    });

    let Some(extension) = path.extension() else {
        return true; // filter files without extension
    };

    let ext = extension.to_string_lossy().to_lowercase();

    // Backup files can have numbers in their name (e.g. 1, 2, 3, etc.)
    if ext.starts_with("bak")
        || ext.starts_with("backup")
        || ext == "wal"
        || ext == "shm"
        || ext.ends_with("-wal")
        || ext.ends_with("-shm")
        || ext.ends_with("-journal")
    {
        return true;
    }

    IGNORED.contains(ext.as_str())
}

/// Returns true if a filesystem event path should trigger reloading `folder`.
/// Filters out entries deeper than `max_scan_depth`, ignored subtrees, and ignored file types.
pub fn is_relevant_watched_path(base_path: &Path, folder: FolderType, event_path: &Path) -> bool {
    let Ok(rel) = event_path.strip_prefix(base_path) else {
        return false;
    };

    let mut depth = 0usize;
    for component in rel.components() {
        if let Component::Normal(os_str) = component {
            depth += 1;
            if is_ignored_entry(Path::new(os_str)) {
                return false;
            }
        }
    }

    if depth == 0 || depth > max_scan_depth(folder) {
        return false;
    }

    if event_path.extension().is_some() && !event_path.is_dir() && is_ignored_file(event_path) {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_watched_paths_by_depth_ignored_dirs_and_noise_files() {
        let docs = Path::new(r"C:\Users\dev\Documents");
        let recent = Path::new(r"C:\Users\dev\AppData\Roaming\Microsoft\Windows\Recent");

        assert!(is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join("report.pdf")
        ));
        assert!(is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join(r"2026\q4\summary.docx")
        ));
        assert!(is_relevant_watched_path(
            recent,
            FolderType::Recent,
            &recent.join("note.lnk")
        ));

        // Too deep for Recent (depth 1) or Documents (depth 5)
        assert!(!is_relevant_watched_path(
            recent,
            FolderType::Recent,
            &recent.join(r"sub\note.lnk")
        ));
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join(r"a\b\c\d\e\too_deep.txt")
        ));

        // Ignored directories anywhere in relative path
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join(r"WeChat Files\wxid\data.docx")
        ));
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join(r"project\node_modules\pkg\index.js")
        ));
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join(r"repo\.git\HEAD")
        ));
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join(r"rust\target\debug\app.exe")
        ));

        // Ignored noisy file extensions
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join("debug.log")
        ));
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join("cache.sqlite3-wal")
        ));
        assert!(!is_relevant_watched_path(
            docs,
            FolderType::Documents,
            &docs.join("draft.tmp")
        ));
    }
}
