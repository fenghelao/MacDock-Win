//! Start Menu and desktop shortcut discovery.

use crate::db::{ApplicationRecord, FileRecord};
use lnk::{encoding::WINDOWS_1252, ShellLink};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub struct ScanReport {
    pub applications: Vec<ApplicationRecord>,
    pub errors: Vec<String>,
}

#[derive(Debug, Default)]
pub struct FileScanReport {
    pub files: Vec<FileRecord>,
    pub errors: Vec<String>,
}

pub fn default_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(data) = dirs::data_dir() {
        roots.push(data.join("Microsoft/Windows/Start Menu/Programs"));
    }
    if let Some(program_data) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(program_data).join("Microsoft/Windows/Start Menu/Programs"));
    }
    if let Some(desktop) = dirs::desktop_dir() {
        roots.push(desktop);
    }
    if let Some(public) = std::env::var_os("PUBLIC") {
        roots.push(PathBuf::from(public).join("Desktop"));
    }
    roots
}

pub fn scan(roots: &[PathBuf]) -> ScanReport {
    let mut report = ScanReport::default();
    for root in roots.iter().filter(|root| root.is_dir()) {
        scan_directory(root, root, &mut report);
    }
    report
}

pub fn scan_files(root: &Path, exclude_patterns: &[String]) -> FileScanReport {
    scan_files_until(root, exclude_patterns, None)
}

pub fn scan_files_until(
    root: &Path,
    exclude_patterns: &[String],
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> FileScanReport {
    scan_files_with_progress(root, exclude_patterns, stop, &mut |_, _| {})
}

pub fn scan_files_with_progress(
    root: &Path,
    exclude_patterns: &[String],
    stop: Option<&std::sync::atomic::AtomicBool>,
    callback: &mut dyn FnMut(usize, &Path),
) -> FileScanReport {
    let mut report = FileScanReport::default();
    callback(0, root);
    if !root.is_dir() {
        report
            .errors
            .push(format!("{} is not a directory", root.display()));
        return report;
    }
    let mut progress = ScanReporter {
        callback,
        last: std::time::Instant::now(),
    };
    scan_files_directory(
        root,
        root,
        exclude_patterns,
        &mut report,
        stop,
        &mut progress,
    );
    (progress.callback)(report.files.len(), root);
    report
}

struct ScanReporter<'a> {
    callback: &'a mut dyn FnMut(usize, &Path),
    last: std::time::Instant,
}

impl ScanReporter<'_> {
    fn tick(&mut self, count: usize, directory: &Path) {
        if self.last.elapsed() >= std::time::Duration::from_millis(250) {
            (self.callback)(count, directory);
            self.last = std::time::Instant::now();
        }
    }
}

/// A notification invalidates just this path (and a newly created subtree).
pub fn scan_changed_path(
    root: &Path,
    path: &Path,
    patterns: &[String],
    recursive: bool,
) -> FileScanReport {
    let mut report = FileScanReport::default();
    if is_excluded(root, path, patterns) {
        return report;
    }
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            report
                .files
                .push(file_record(root, path, &metadata, "directory"));
            if recursive && !is_reparse_point(&metadata) {
                let mut ignore = |_: usize, _: &Path| {};
                let mut progress = ScanReporter {
                    callback: &mut ignore,
                    last: std::time::Instant::now(),
                };
                scan_files_directory(root, path, patterns, &mut report, None, &mut progress);
            }
        }
        Ok(metadata) if metadata.is_file() => report
            .files
            .push(file_record(root, path, &metadata, "file")),
        Ok(_) => {}
        Err(error) => report.errors.push(format!("{}: {error}", path.display())),
    }
    report
}

fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

fn scan_files_directory(
    root: &Path,
    directory: &Path,
    patterns: &[String],
    report: &mut FileScanReport,
    stop: Option<&std::sync::atomic::AtomicBool>,
    progress: &mut ScanReporter<'_>,
) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            report
                .errors
                .push(format!("{}: {error}", directory.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire)) {
            break;
        }
        let path = entry.path();
        if is_excluded(root, &path, patterns) {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                report.errors.push(format!("{}: {error}", path.display()));
                continue;
            }
        };
        if metadata.is_dir() {
            report
                .files
                .push(file_record(root, &path, &metadata, "directory"));
            progress.tick(report.files.len(), directory);
            if !is_reparse_point(&metadata) {
                scan_files_directory(root, &path, patterns, report, stop, progress);
            }
        } else if metadata.is_file() {
            report
                .files
                .push(file_record(root, &path, &metadata, "file"));
            progress.tick(report.files.len(), directory);
        }
    }
}

fn file_record(root: &Path, path: &Path, metadata: &fs::Metadata, kind: &str) -> FileRecord {
    FileRecord {
        kind: kind.to_owned(),
        name: path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        path: path.to_string_lossy().into_owned(),
        parent_path: path
            .parent()
            .map(|value| value.to_string_lossy().into_owned()),
        mtime: metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64),
        size: metadata.is_file().then_some(metadata.len() as i64),
        source: crate::db::file_source(&root.to_string_lossy()),
    }
}

pub fn is_drive_root(root: &Path) -> bool {
    let mut has_root_or_prefix = false;
    for component in root.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                has_root_or_prefix = true;
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir | std::path::Component::Normal(_) => {
                return false;
            }
        }
    }
    has_root_or_prefix
}

/// Built-in exclusions applied only when a user indexes an entire drive root
/// (e.g. `C:\`, `D:\`, `E:\`). Scoped folders and temporary test roots stay untouched.
pub fn default_drive_root_exclusions(root: &Path) -> Vec<String> {
    if !is_drive_root(root) {
        return Vec::new();
    }
    [
        "$RECYCLE.BIN",
        "System Volume Information",
        "Recovery",
        "Config.Msi",
        "PerfLogs",
        "pagefile.sys",
        "hiberfil.sys",
        "swapfile.sys",
        "DumpStack.log.tmp",
        "node_modules",
        ".git",
        ".hg",
        ".svn",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".next",
        ".nuxt",
        ".turbo",
        ".parcel-cache",
        ".gradle",
        ".venv",
        "venv",
        "CMakeFiles",
        "cmake-build-*",
        "_apkwork",
        "Windows/**",
        "Program Files/**",
        "Program Files (x86)/**",
        "ProgramData/**",
        "OneDriveTemp/**",
        "MSOCache/**",
        "Temp/**",
        "tmp/**",
        "ProgramData/Package Cache/**",
        "ProgramData/Microsoft/Windows Defender/**",
        "ProgramData/USOShared/**",
        "target/debug",
        "target/release",
        "target/preview",
        "*/target/debug",
        "*/target/release",
        "*/target/preview",
        "*/AppData/**",
        "*/Application Data/**",
        "*/Local Settings/**",
        "*/Cookies/**",
        "*/NetHood/**",
        "*/PrintHood/**",
        "*/Recent/**",
        "*/SendTo/**",
        "*/.cargo/registry",
        "*/.cargo/git",
        "*/.rustup/toolchains",
        "*/.vscode/extensions/**",
        "*/.cursor/extensions/**",
        "*/.claude/**",
        "*/.codex/**",
        "*/.cache/**",
        "*/.ccache/**",
        "*/.jlstudio/.ccache/**",
        "*/.workbuddy/plugins/**",
        "*/.workbuddy/connectors-marketplace/**",
        "*/.workbuddy/connectors-marketplace-sources/**",
        "*/.gemini/antigravity/brain/**",
        "*/.gemini/antigravity/implicit/**",
        "*/.gemini/antigravity/browser*/**",
        "*/.m2/repository/**",
        "*/.nuget/packages/**",
        "*/.npm/**",
        "*/.bun/install/**",
        "*/AppData/Local/Temp",
        "*/AppData/Local/Packages",
        "*/AppData/Local/Google/Chrome/User Data",
        "*/AppData/Local/Microsoft/Edge/User Data",
        "*/AppData/Local/Mozilla/Firefox/Profiles",
        "*/AppData/Local/Listrun",
        "*/AppData/Local/com.seelen.seelen-ui/logs",
        "*/AppData/Local/com.seelen.seelen-ui/cache",
        "*/AppData/Local/CrashDumps",
        "*/AppData/Local/D3DSCache",
        "*/AppData/Local/npm-cache",
        "*/AppData/Local/pnpm/store",
        "*/AppData/Local/pip/Cache",
        "*/AppData/Local/uv/cache",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Returns recommended user folders (replacing a whole system-drive root) plus
/// non-system data drives with clean build/cache exclusion lists.
pub fn recommended_locations() -> Vec<(PathBuf, Vec<String>)> {
    let project_exclusions: Vec<String> = [
        "node_modules",
        ".git",
        "$RECYCLE.BIN",
        "System Volume Information",
        "target/debug",
        "target/release",
        "target/preview",
        ".venv",
        "venv",
        "CMakeFiles",
        "_apkwork",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push_unique = |path: PathBuf, patterns: &[String]| {
        if !path.is_dir() {
            return;
        }
        let key = path.to_string_lossy().to_lowercase();
        if seen.insert(key) {
            result.push((path, patterns.to_vec()));
        }
    };

    if let Some(desktop) = dirs::desktop_dir() {
        push_unique(desktop, &project_exclusions);
    }
    if let Some(documents) = dirs::document_dir() {
        push_unique(documents, &project_exclusions);
    }
    if let Some(downloads) = dirs::download_dir() {
        push_unique(downloads, &project_exclusions);
    }
    if let Some(pictures) = dirs::picture_dir() {
        push_unique(pictures, &project_exclusions);
    }
    if let Some(videos) = dirs::video_dir() {
        push_unique(videos, &project_exclusions);
    }
    if let Some(home) = dirs::home_dir() {
        push_unique(
            home.join(".gemini/antigravity/scratch"),
            &project_exclusions,
        );
        push_unique(home.join("source"), &project_exclusions);
    }

    #[cfg(windows)]
    {
        let system_drive = std::env::var("SystemDrive")
            .unwrap_or_else(|_| "C:".to_owned())
            .trim_end_matches(['\\', '/'])
            .to_uppercase();
        let data_drive_exclusions: Vec<String> = [
            "node_modules",
            ".git",
            "$RECYCLE.BIN",
            "System Volume Information",
            "Program Files/**",
            "Program Files (x86)/**",
            "target/debug",
            "target/release",
            "target/preview",
            "build",
            "out",
            "output",
            "artifacts",
            ".venv",
            "venv",
            ".claude",
            "CMakeFiles",
            "_apkwork",
            "tmp",
            "Temp",
            "tmp_*",
            "claude_temp",
            "临时文件",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        for letter in b'D'..=b'Z' {
            let drive = format!("{}:", letter as char);
            if drive == system_drive {
                continue;
            }
            let root = PathBuf::from(format!(r"{drive}\"));
            push_unique(root, &data_drive_exclusions);
        }
    }

    result
}

fn normalize_path_slashes(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/").to_lowercase();
    if normalized.len() > 3 {
        normalized.trim_end_matches('/').to_owned()
    } else {
        normalized
    }
}

fn is_absolute_pattern(pattern: &str) -> bool {
    if cfg!(windows) {
        (pattern.len() >= 2 && pattern.as_bytes()[1] == b':') || pattern.starts_with("//")
    } else {
        pattern.starts_with('/') || (pattern.len() >= 2 && pattern.as_bytes()[1] == b':')
    }
}

fn matches_segment_subpath(target: &str, pattern: &str) -> bool {
    if target == pattern {
        return true;
    }
    if let Some(rest) = target.strip_prefix(pattern) {
        if rest.starts_with('/') {
            return true;
        }
    }
    let needle_mid = format!("/{pattern}/");
    if target.contains(&needle_mid) {
        return true;
    }
    let needle_end = format!("/{pattern}");
    target.ends_with(&needle_end)
}

pub fn is_excluded(root: &Path, path: &Path, patterns: &[String]) -> bool {
    let relative = path.strip_prefix(root).ok().map(|rel| {
        rel.to_string_lossy()
            .replace('\\', "/")
            .trim_matches('/')
            .to_lowercase()
    });
    let full = normalize_path_slashes(path);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase());

    patterns.iter().any(|raw_pattern| {
        let mut pattern = raw_pattern.trim().replace('\\', "/").to_lowercase();
        let mut root_anchored = pattern.starts_with('/') && !is_absolute_pattern(&pattern);
        if root_anchored {
            pattern = pattern.trim_start_matches('/').to_owned();
        }
        while let Some(stripped) = pattern.strip_prefix("./") {
            pattern = stripped.to_owned();
        }
        while let Some(stripped) = pattern.strip_prefix("**/") {
            pattern = stripped.to_owned();
            root_anchored = false;
        }
        if pattern.len() > 3 {
            pattern = pattern.trim_end_matches('/').to_owned();
        }
        if pattern.is_empty() {
            return false;
        }

        if !pattern.contains('/') {
            // Single-segment patterns match any segment strictly inside `root`
            // (never ancestor directories above `root`), unless anchored with `/`.
            if let Some(rel) = &relative {
                if rel.is_empty() {
                    return false;
                }
                if root_anchored {
                    rel.split('/')
                        .next()
                        .is_some_and(|segment| glob_matches(&pattern, segment))
                } else {
                    rel.split('/')
                        .any(|segment| !segment.is_empty() && glob_matches(&pattern, segment))
                }
            } else if root_anchored {
                false
            } else {
                file_name
                    .as_deref()
                    .is_some_and(|name| glob_matches(&pattern, name))
            }
        } else {
            let target = if is_absolute_pattern(&pattern) {
                full.as_str()
            } else {
                let Some(rel) = relative.as_deref().filter(|rel| !rel.is_empty()) else {
                    return false;
                };
                rel
            };
            let has_wildcards = pattern.contains('*') || pattern.contains('?');
            if !has_wildcards {
                if is_absolute_pattern(&pattern) || root_anchored {
                    target == pattern
                        || target
                            .strip_prefix(pattern.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                } else {
                    matches_segment_subpath(target, &pattern)
                }
            } else if glob_matches(&pattern, target)
                || glob_matches(&format!("{pattern}/*"), target)
            {
                true
            } else if let Some(base) = pattern
                .strip_suffix("/**")
                .or_else(|| pattern.strip_suffix("/*"))
            {
                if base.is_empty() {
                    false
                } else if !base.contains('*') && !base.contains('?') {
                    target == base
                        || target
                            .strip_prefix(base)
                            .is_some_and(|rest| rest.starts_with('/'))
                } else {
                    glob_matches(base, target) || glob_matches(&format!("{base}/*"), target)
                }
            } else {
                false
            }
        }
    })
}

fn glob_matches(pattern: &str, value: &str) -> bool {
    let mut pattern_index = 0;
    let mut value_index = 0;
    let mut star = None;
    let mut star_value = 0;
    let pattern = pattern.as_bytes();
    let value = value.as_bytes();
    while value_index < value.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == value[value_index] || pattern[pattern_index] == b'?')
        {
            pattern_index += 1;
            value_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star = Some(pattern_index);
            pattern_index += 1;
            star_value = value_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            star_value += 1;
            value_index = star_value;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

fn scan_directory(root: &Path, directory: &Path, report: &mut ScanReport) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            report
                .errors
                .push(format!("{}: {error}", directory.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_directory(root, &path, report);
            continue;
        }
        if path
            .extension()
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("lnk"))
        {
            continue;
        }
        match parse_shortcut(root, &path) {
            Ok(application) => report.applications.push(application),
            Err(error) => report.errors.push(format!("{}: {error}", path.display())),
        }
    }
}

fn parse_shortcut(root: &Path, path: &Path) -> Result<ApplicationRecord, String> {
    let shortcut = ShellLink::open(path, WINDOWS_1252).map_err(|error| error.to_string())?;
    let name = shortcut
        .string_data()
        .name_string()
        .clone()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            path.file_stem()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .ok_or_else(|| "shortcut has no display name".to_owned())?;
    let target = shortcut.link_target().unwrap_or_default();
    Ok(ApplicationRecord {
        name,
        path: path.to_string_lossy().into_owned(),
        aliases: target,
        parent_path: path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned()),
        source: source_for(root),
    })
}

fn source_for(root: &Path) -> String {
    let root = root.to_string_lossy().to_lowercase();
    if root.contains("desktop") {
        "desktop"
    } else {
        "start_menu"
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_and_commit_progress_report_real_counts_and_preserve_partial_cache() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("child")).unwrap();
        fs::write(root.join("child/file.txt"), "x").unwrap();
        fs::write(root.join("ignored.txt"), "x").unwrap();
        let mut counts = vec![];
        let scan =
            scan_files_with_progress(root, &["ignored.txt".into()], None, &mut |count, _| {
                counts.push(count)
            });
        assert!(scan.errors.is_empty());
        assert_eq!(scan.files.len(), 2);
        assert_eq!(counts.first(), Some(&0));
        assert_eq!(counts.last(), Some(&2));
        assert!(counts.windows(2).all(|pair| pair[0] <= pair[1]));
        let connection = crate::db::open_in_memory().unwrap();
        let mut written = vec![];
        crate::db::update_files_with_progress(
            &connection,
            &root.to_string_lossy(),
            &scan.files,
            true,
            |done, total| written.push((done, total)),
        )
        .unwrap();
        assert_eq!(written.first(), Some(&(0, 2)));
        assert_eq!(written.last(), Some(&(2, 2)));
        assert_eq!(
            crate::db::indexed_count(&connection, &root.to_string_lossy()).unwrap(),
            2
        );
        crate::db::update_files_with_progress(
            &connection,
            &root.to_string_lossy(),
            &scan.files[..1],
            false,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(
            crate::db::indexed_count(&connection, &root.to_string_lossy()).unwrap(),
            2
        );
    }

    #[test]
    fn scan_ignores_non_shortcuts_and_missing_roots() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("readme.txt"), "not a shortcut").unwrap();
        let report = scan(&[root.path().to_path_buf(), root.path().join("missing")]);
        assert!(report.applications.is_empty());
        assert!(report.errors.is_empty());
    }

    #[test]
    fn file_scan_applies_glob_exclusions() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("build")).unwrap();
        fs::write(root.path().join("keep.txt"), "ok").unwrap();
        fs::write(root.path().join("build\u{005c}drop.txt"), "no").unwrap();
        let report = scan_files(root.path(), &["build/**".into(), "*.tmp".into()]);
        assert!(report.files.iter().any(|file| file.name == "keep.txt"));
        assert!(!report.files.iter().any(|file| file.name == "drop.txt"));
    }

    #[test]
    fn nested_single_segment_and_drive_root_exclusions_work_accurately() {
        assert!(is_drive_root(Path::new(r"C:\")));
        assert!(is_drive_root(Path::new(r"D:\")));
        assert!(!is_drive_root(Path::new(r"C:\Users\dev")));
        assert!(default_drive_root_exclusions(Path::new(r"C:\Users\dev")).is_empty());

        let drive = Path::new(r"C:\");
        let defaults = default_drive_root_exclusions(drive);
        assert!(is_excluded(
            drive,
            Path::new(r"C:\projects\web\node_modules\pkg\index.js"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\projects\repo\.git\HEAD"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\Windows\WinSxS\foo.dll"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\Users\admin\AppData\Local\Temp\abc.tmp"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\Users\admin\AppData\Local\Listrun\listrun.sqlite3-wal"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\Program Files\LibreOffice\program\soffice.exe"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\Users\admin\AppData\Roaming\Code\Cache\data"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\projects\py\.venv\Lib\site-packages\pkg.py"),
            &defaults
        ));
        assert!(is_excluded(
            drive,
            Path::new(r"C:\projects\rust\target\preview\app.exe"),
            &defaults
        ));
        // Nested source folders named `windows` must stay indexed.
        assert!(!is_excluded(
            drive,
            Path::new(r"C:\projects\app\src\windows\tray.rs"),
            &defaults
        ));
        assert!(!is_excluded(
            drive,
            Path::new(r"C:\Users\admin\Documents\notes.md"),
            &defaults
        ));
        // Absolute path exclusion for internal directories.
        let abs = vec![r"C:\Users\admin\AppData\Local\Listrun".to_owned()];
        assert!(is_excluded(
            drive,
            Path::new(r"C:\Users\admin\AppData\Local\Listrun\listrun.sqlite3"),
            &abs
        ));
        // Single-segment patterns never match ancestors above `root`.
        let scoped = Path::new(r"C:\Users\admin\AppData\Local\Temp\workspace");
        assert!(!is_excluded(
            scoped,
            &scoped.join("keep.txt"),
            &["temp".to_owned()]
        ));
    }

    #[test]
    fn unanchored_and_anchored_multi_segment_exclusions_work() {
        let scratch = Path::new(r"C:\scratch");
        let unanchored = vec![
            "target/debug".to_owned(),
            "target/release".to_owned(),
            "target/preview".to_owned(),
        ];
        assert!(is_excluded(
            scratch,
            Path::new(r"C:\scratch\MacDock-Win\target\debug\deps\libfoo.rmeta"),
            &unanchored
        ));
        assert!(is_excluded(
            scratch,
            Path::new(r"C:\scratch\MacDock-Win\target\release\app.exe"),
            &unanchored
        ));
        assert!(is_excluded(
            Path::new(r"E:\"),
            Path::new(r"E:\repos\demo\target\preview\app.exe"),
            &unanchored
        ));
        assert!(!is_excluded(
            scratch,
            Path::new(r"C:\scratch\MacDock-Win\src\target\debug_notes.md"),
            &unanchored
        ));

        // Leading slash anchors relative match to the root itself.
        let anchored = vec!["/target/debug".to_owned()];
        assert!(is_excluded(
            scratch,
            Path::new(r"C:\scratch\target\debug\foo"),
            &anchored
        ));
        assert!(!is_excluded(
            scratch,
            Path::new(r"C:\scratch\MacDock-Win\target\debug\foo"),
            &anchored
        ));

        // Leading `**/` matches at both root and nested depths.
        let globstar = vec!["**/target/debug".to_owned()];
        assert!(is_excluded(
            scratch,
            Path::new(r"C:\scratch\target\debug\foo"),
            &globstar
        ));
        assert!(is_excluded(
            scratch,
            Path::new(r"C:\scratch\MacDock-Win\target\debug\foo"),
            &globstar
        ));

        // Drive-root wildcard pattern must still keep nested source folders.
        let drive = Path::new(r"C:\");
        let defaults = default_drive_root_exclusions(drive);
        assert!(!is_excluded(
            drive,
            Path::new(r"C:\projects\app\src\windows\tray.rs"),
            &defaults
        ));
    }
}
