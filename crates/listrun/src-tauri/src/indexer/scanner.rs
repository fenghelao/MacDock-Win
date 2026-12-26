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

pub fn is_excluded(root: &Path, path: &Path, patterns: &[String]) -> bool {
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let full = path.to_string_lossy().replace('\\', "/");
    patterns.iter().any(|pattern| {
        let pattern = pattern.trim().replace('\\', "/");
        !pattern.is_empty()
            && (glob_matches(&pattern.to_lowercase(), &relative.to_lowercase())
                || glob_matches(&pattern.to_lowercase(), &full.to_lowercase()))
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
}
