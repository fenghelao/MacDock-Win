//! Hot-reloadable compatibility rules for file dialogs, keyed by exe + window class.
//!
//! Built-in defaults ship inside the binary; `%LOCALAPPDATA%\Listrun\compat.toml`
//! can override them without a new release. The user file is re-read whenever
//! its modification time changes. An invalid user file never disables the
//! feature: the previous good rules (or the defaults) stay active and the parse
//! error is surfaced through diagnostics.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub const DEFAULT_RULES: &str = include_str!("compat_default.toml");
pub const USER_RULES_FILE: &str = "compat.toml";

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    #[default]
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WriteMethod {
    /// Characters posted to the edit as if typed; updates the dialog's model.
    #[default]
    Type,
    UiaValue,
    WmSettext,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubmitMethod {
    #[default]
    Enter,
    Idok,
}

fn any() -> String {
    "*".to_owned()
}

fn enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(default = "any")]
    pub exe: String,
    #[serde(default = "any")]
    pub class: String,
    #[serde(default)]
    pub support: Support,
    #[serde(default)]
    pub anchors: Vec<String>,
    #[serde(default)]
    pub write: WriteMethod,
    #[serde(default)]
    pub submit: SubmitMethod,
    #[serde(default = "enabled")]
    pub restore_file_name: bool,
}

impl Rule {
    /// `None` when the rule does not apply; otherwise a specificity score.
    fn specificity(&self, exe: &str, class: &str) -> Option<u8> {
        if !glob_match(&self.exe, exe) || !glob_match(&self.class, class) {
            return None;
        }
        let exe_score = if self.exe.contains('*') { 0 } else { 2 };
        let class_score = if self.class.contains('*') { 0 } else { 1 };
        Some(exe_score + class_score)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(default, rename = "rule")]
    rules: Vec<Rule>,
}

pub fn parse_rules(source: &str) -> Result<Vec<Rule>, String> {
    toml::from_str::<RuleFile>(source)
        .map(|file| file.rules)
        .map_err(|error| error.to_string())
}

pub fn default_rules() -> Vec<Rule> {
    parse_rules(DEFAULT_RULES).expect("built-in compat rules must parse")
}

/// Picks the most specific rule; earlier rules win ties.
pub fn resolve<'a>(rules: &'a [Rule], exe: &str, class: &str) -> Option<&'a Rule> {
    let mut best: Option<(u8, &Rule)> = None;
    for rule in rules {
        if let Some(score) = rule.specificity(exe, class) {
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, rule));
            }
        }
    }
    best.map(|(_, rule)| rule)
}

/// Case-insensitive glob supporting `*` only.
pub fn glob_match(pattern: &str, value: &str) -> bool {
    let pattern = pattern.to_lowercase();
    let value = value.to_lowercase();
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == value;
    }
    let mut rest = value.as_str();
    let first = parts[0];
    if !rest.starts_with(first) {
        return false;
    }
    rest = &rest[first.len()..];
    let last = parts[parts.len() - 1];
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(index) => rest = &rest[index + middle.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CompatStatus {
    pub user_file: String,
    pub user_rules: usize,
    pub default_rules: usize,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct Loaded {
    modified: Option<SystemTime>,
    present: bool,
    user_rules: Vec<Rule>,
    last_error: Option<String>,
}

/// Rule store: user rules (checked first) followed by the built-in defaults.
pub struct CompatStore {
    user_file: PathBuf,
    defaults: Vec<Rule>,
    loaded: Mutex<Loaded>,
}

impl CompatStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            user_file: data_dir.join(USER_RULES_FILE),
            defaults: default_rules(),
            loaded: Mutex::new(Loaded::default()),
        }
    }

    /// Resolves a rule for `exe` + `class`, reloading the user file if it changed.
    pub fn resolve(&self, exe: &str, class: &str) -> Option<Rule> {
        let mut loaded = match self.loaded.lock() {
            Ok(loaded) => loaded,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.refresh(&mut loaded);
        let mut combined = loaded.user_rules.clone();
        combined.extend(self.defaults.iter().cloned());
        resolve(&combined, exe, class).cloned()
    }

    pub fn status(&self) -> CompatStatus {
        let mut loaded = match self.loaded.lock() {
            Ok(loaded) => loaded,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.refresh(&mut loaded);
        CompatStatus {
            user_file: self.user_file.to_string_lossy().into_owned(),
            user_rules: loaded.user_rules.len(),
            default_rules: self.defaults.len(),
            last_error: loaded.last_error.clone(),
        }
    }

    fn refresh(&self, loaded: &mut Loaded) {
        let modified = std::fs::metadata(&self.user_file)
            .and_then(|metadata| metadata.modified())
            .ok();
        let present = self.user_file.is_file();
        if present == loaded.present && modified == loaded.modified {
            return;
        }
        loaded.present = present;
        loaded.modified = modified;
        if !present {
            loaded.user_rules.clear();
            loaded.last_error = None;
            return;
        }
        match std::fs::read_to_string(&self.user_file)
            .map_err(|error| error.to_string())
            .and_then(|source| parse_rules(&source))
        {
            Ok(rules) => {
                loaded.user_rules = rules;
                loaded.last_error = None;
            }
            Err(error) => {
                // Keep the previous good user rules; defaults always remain.
                tracing::warn!("compat rules file is invalid; keeping previous rules");
                loaded.last_error = Some(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_rules_cover_common_dialogs_and_self_drawn_toolkits() {
        let rules = default_rules();
        let dialog = resolve(&rules, "notepad.exe", "#32770").unwrap();
        assert_eq!(dialog.support, Support::Supported);
        assert_eq!(dialog.anchors, vec!["1148", "1001", "1152"]);
        assert_eq!(dialog.submit, SubmitMethod::Enter);
        assert_eq!(dialog.write, WriteMethod::Type);
        assert!(dialog.restore_file_name);
        let qt = resolve(&rules, "obs64.exe", "Qt652QWindowIcon").unwrap();
        assert_eq!(qt.support, Support::Unsupported);
        assert!(resolve(&rules, "notepad.exe", "Notepad").is_none());
    }

    #[test]
    fn most_specific_rule_wins_and_earlier_rules_break_ties() {
        let rules = parse_rules(
            r##"
            [[rule]]
            class = "#32770"
            anchors = ["first"]
            [[rule]]
            class = "#32770"
            anchors = ["second"]
            [[rule]]
            exe = "WINWORD.EXE"
            class = "#32770"
            submit = "idok"
            write = "wm_settext"
            [[rule]]
            exe = "winword.exe"
            support = "unsupported"
            "##,
        )
        .unwrap();
        assert_eq!(
            resolve(&rules, "notepad.exe", "#32770").unwrap().anchors,
            vec!["first"]
        );
        let word = resolve(&rules, "winword.exe", "#32770").unwrap();
        assert_eq!(word.submit, SubmitMethod::Idok);
        assert_eq!(word.write, WriteMethod::WmSettext);
        assert_eq!(
            resolve(&rules, "winword.exe", "OpusApp").unwrap().support,
            Support::Unsupported
        );
    }

    #[test]
    fn rejects_unknown_fields_and_values() {
        assert!(parse_rules("[[rule]]\nsubmit = \"click\"").is_err());
        assert!(parse_rules("[[rule]]\nanchor = [\"1\"]").is_err());
        assert!(parse_rules("[[rules]]\nexe = \"a.exe\"").is_err());
    }

    #[test]
    fn glob_supports_prefix_suffix_and_infix_wildcards() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("Qt*QWindowIcon", "qt5qwindowicon"));
        assert!(glob_match("*.EXE", "code.exe"));
        assert!(glob_match("a*b*c", "a-x-b-y-c"));
        assert!(!glob_match("a*b*c", "a-x-c-y-b"));
        assert!(!glob_match("Qt*Icon", "Qt"));
        assert!(!glob_match("#32770", "#327700"));
    }

    #[test]
    fn user_file_overrides_defaults_and_reloads_when_changed() {
        let directory = tempfile::tempdir().unwrap();
        let store = CompatStore::new(directory.path());
        assert_eq!(
            store.resolve("app.exe", "#32770").unwrap().anchors[0],
            "1148"
        );

        let user_file = directory.path().join(USER_RULES_FILE);
        std::fs::write(
            &user_file,
            "[[rule]]\nexe = \"app.exe\"\nclass = \"#32770\"\nanchors = [\"42\"]\n",
        )
        .unwrap();
        assert_eq!(
            store.resolve("app.exe", "#32770").unwrap().anchors,
            vec!["42"]
        );
        assert_eq!(
            store.resolve("other.exe", "#32770").unwrap().anchors[0],
            "1148"
        );

        // A broken edit keeps the last good rules and reports the error.
        std::fs::write(&user_file, "[[rule]\nexe = ").unwrap();
        bump_mtime(&user_file);
        assert_eq!(
            store.resolve("app.exe", "#32770").unwrap().anchors,
            vec!["42"]
        );
        let status = store.status();
        assert!(status.last_error.is_some());
        assert_eq!(status.user_rules, 1);

        std::fs::remove_file(&user_file).unwrap();
        assert_eq!(
            store.resolve("app.exe", "#32770").unwrap().anchors[0],
            "1148"
        );
        assert!(store.status().last_error.is_none());
    }

    fn bump_mtime(path: &Path) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
    }
}
