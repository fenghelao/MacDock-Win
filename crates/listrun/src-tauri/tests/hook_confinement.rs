//! Keyboard hook confinement (M4.0 zero-hook rule, relaxed only by M4.3).
//!
//! M4.0–M4.2 shipped without any keyboard hook. M4.3 adds exactly one
//! optional low-level keyboard hook, on by default with its own switch; M4.4
//! (double Ctrl, also on by default) shares that same hook instead of adding
//! one. This guard scans every Rust and TypeScript source file so that a
//! future change cannot quietly spread hooks around:
//!
//! * mouse/message hooks, remote-memory writes and remote threads appear
//!   nowhere;
//! * the hook-install API and the low-level keyboard hook id appear only in
//!   `src-tauri/src/trigger/typed.rs`, which installs it in a single place;
//! * that install is only reachable from `KeyboardHook::apply` with at least
//!   one feature wanted, which the integration asks for only when the M4.3
//!   or the M4.4 switch is on (covered by unit tests in `typed.rs`,
//!   `config.rs` and `integration.rs`).
//!
//! Needles are assembled at run time so this guard does not match itself.

use std::path::{Path, PathBuf};

fn sources(root: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(
                name.as_str(),
                "target" | "node_modules" | "dist" | "gen" | ".git"
            ) {
                sources(&path, found);
            }
        } else if path
            .extension()
            .is_some_and(|extension| matches!(extension.to_str(), Some("rs" | "ts" | "tsx")))
        {
            found.push(path);
        }
    }
}

fn repository_sources() -> (PathBuf, Vec<PathBuf>) {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri has a parent")
        .to_path_buf();
    let mut files = Vec::new();
    sources(&repository.join("src-tauri").join("src"), &mut files);
    sources(&repository.join("src-tauri").join("tests"), &mut files);
    sources(&repository.join("src"), &mut files);
    assert!(
        files.len() > 20,
        "source scan found too few files: {}",
        files.len()
    );
    (repository, files)
}

fn hook_module(repository: &Path) -> PathBuf {
    repository
        .join("src-tauri")
        .join("src")
        .join("trigger")
        .join("typed.rs")
}

#[test]
fn no_source_file_installs_a_mouse_hook_or_touches_other_processes() {
    let (_, files) = repository_sources();
    let needles = [
        format!("{}{}", "WH_", "MOUSE"),
        format!("{}{}", "WH_", "GETMESSAGE"),
        format!("{}{}", "WH_", "CALLWNDPROC"),
        format!("{}{}", "WriteProcess", "Memory"),
        format!("{}{}", "VirtualAlloc", "Ex"),
        format!("{}{}", "CreateRemote", "Thread"),
    ];
    let offenders: Vec<String> = files
        .iter()
        .filter_map(|file| {
            let text = std::fs::read_to_string(file).ok()?;
            needles
                .iter()
                .find(|needle| text.contains(needle.as_str()))
                .map(|needle| format!("{} uses {needle}", file.display()))
        })
        .collect();
    assert!(offenders.is_empty(), "{offenders:#?}");
}

#[test]
fn the_keyboard_hook_lives_in_the_trigger_module_only() {
    let (repository, files) = repository_sources();
    let allowed = hook_module(&repository);
    assert!(files.contains(&allowed), "{} is scanned", allowed.display());
    let needles = [
        format!("{}{}", "SetWindows", "HookEx"),
        format!("{}{}", "WH_", "KEYBOARD"),
    ];
    let offenders: Vec<String> = files
        .iter()
        .filter(|file| **file != allowed)
        .filter_map(|file| {
            let text = std::fs::read_to_string(file).ok()?;
            needles
                .iter()
                .find(|needle| text.contains(needle.as_str()))
                .map(|needle| format!("{} uses {needle}", file.display()))
        })
        .collect();
    assert!(offenders.is_empty(), "{offenders:#?}");
}

#[test]
fn the_trigger_module_installs_one_low_level_hook_in_one_place() {
    let (repository, _) = repository_sources();
    let text = std::fs::read_to_string(hook_module(&repository)).expect("typed.rs is readable");
    let install = format!("{}{}(", "SetWindows", "HookExW");
    assert_eq!(
        text.matches(install.as_str()).count(),
        1,
        "exactly one install call"
    );
    // The single install is the low-level keyboard hook, for all threads of
    // the desktop (thread id 0) — no DLL, nothing loaded into other processes.
    let call = text
        .split(install.as_str())
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .expect("install call arguments");
    assert!(
        call.contains(&format!("{}{}", "WH_KEY", "BOARD_LL")),
        "{call}"
    );
    // It is installed by the hook thread, which only `SystemHost::start`
    // spawns, which only `KeyboardHook::apply` calls — after its all-off
    // branch returned.
    let body_of = |name: &str| -> String {
        text.split(name)
            .nth(1)
            .map(|rest| rest.chars().take(1_500).collect())
            .unwrap_or_default()
    };
    assert!(body_of("fn hook_loop(").contains(&install));
    assert_eq!(
        text.matches("spawn_loop(\"listrun-keyboard-hook\"").count(),
        1
    );
    assert!(
        body_of("impl HookHost for SystemHost").contains("spawn_loop(\"listrun-keyboard-hook\"")
    );
    assert_eq!(text.matches("self.host.start(").count(), 1);
    let apply = body_of("pub fn apply(&self, wanted: HookFeatures)");
    let off = apply.find("if !wanted.any()").expect("all-off branch");
    let start = apply.find("self.host.start(").expect("install branch");
    assert!(off < start, "the hook is only started when it is wanted");
}
