//! Application paths and validated, versioned settings.

use crate::error::{AppError, AppResult};
use crate::trigger::double_ctrl::{DEFAULT_INTERVAL_MS, MAX_INTERVAL_MS, MIN_INTERVAL_MS};
use crate::trigger::typed::HookFeatures;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SETTINGS_VERSION: u32 = 2;

/// M4 file-manager integration. Every integration point has its own runtime
/// switch; `enabled` is the master switch that stops the whole feature
/// (context thread, hotkeys, popups) at once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct IntegrationSettings {
    pub enabled: bool,
    pub quick_switch: bool,
    pub reverse_switch: bool,
    pub recent_folders: bool,
    pub quick_switch_hotkey: String,
    pub reverse_switch_hotkey: String,
    /// M4.1 Explorer filter popup (own runtime switch, default on).
    pub explorer_filter: bool,
    pub explorer_filter_hotkey: String,
    /// What Enter does on a popup row: `select` it in Explorer or `open` it.
    /// Ctrl+Enter always does the other one.
    pub filter_enter_action: String,
    /// M4.2 file-dialog popup (own runtime switch, default on).
    pub dialog_filter: bool,
    /// Own chord for the dialog popup; empty (the default) shares
    /// `explorer_filter_hotkey`, dispatched by the kind of window in front.
    pub dialog_filter_hotkey: String,
    /// M4.3 type-to-filter: typing into Explorer or a file dialog opens the
    /// popup with the typed key. Needs the only keyboard hook of the app, so
    /// it has its own switch; **on by default**, one click turns it off.
    pub type_to_filter: bool,
    /// M4.4 double Ctrl: tapping Ctrl twice opens the quick switch. Rides on
    /// the same keyboard hook as M4.3, with its own switch, **on by default**.
    pub double_ctrl: bool,
    /// Maximum interval between the two Ctrl presses (100–600 ms).
    pub double_ctrl_interval_ms: u32,
    /// Where the double tap works: `global` (any window in front) or
    /// `file_windows` (only Explorer and file dialogs).
    pub double_ctrl_scope: String,
}

/// Values of [`IntegrationSettings::double_ctrl_scope`].
pub const DOUBLE_CTRL_SCOPES: [&str; 2] = ["global", "file_windows"];

impl IntegrationSettings {
    /// The M4.3 keyboard hook should be installed: master switch, M4.3
    /// switch and at least one popup it can open are all on.
    pub fn type_trigger_wanted(&self) -> bool {
        self.enabled && self.type_to_filter && (self.explorer_filter || self.dialog_filter)
    }

    /// M4.4 wants the keyboard hook: master switch, its switch and the quick
    /// switch it opens are all on.
    pub fn double_ctrl_wanted(&self) -> bool {
        self.enabled && self.double_ctrl && self.quick_switch
    }

    /// What the one keyboard hook should serve; both features by default,
    /// nothing (no hook) once both switches or the master switch are off.
    pub fn hook_features(&self) -> HookFeatures {
        HookFeatures {
            typed: self.type_trigger_wanted(),
            double_ctrl_ms: self
                .double_ctrl_wanted()
                .then_some(self.double_ctrl_interval_ms),
        }
    }

    /// The double tap only counts with Explorer or a file dialog in front.
    pub fn double_ctrl_file_windows_only(&self) -> bool {
        self.double_ctrl_scope == "file_windows"
    }

    /// The dialog popup is summoned by its own chord rather than the shared
    /// popup hotkey (the same chord written twice counts as shared).
    pub fn dialog_filter_has_own_hotkey(&self) -> bool {
        let own = self.dialog_filter_hotkey.trim();
        if own.is_empty() {
            return false;
        }
        let shared = self.explorer_filter_hotkey.trim();
        match (
            own.parse::<tauri_plugin_global_shortcut::Shortcut>(),
            shared.parse::<tauri_plugin_global_shortcut::Shortcut>(),
        ) {
            (Ok(own), Ok(shared)) => own.id() != shared.id(),
            _ => !own.eq_ignore_ascii_case(shared),
        }
    }
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            quick_switch: true,
            reverse_switch: true,
            recent_folders: true,
            quick_switch_hotkey: "Ctrl+Alt+G".to_owned(),
            reverse_switch_hotkey: "Ctrl+Alt+Shift+G".to_owned(),
            explorer_filter: true,
            explorer_filter_hotkey: "Ctrl+Alt+F".to_owned(),
            filter_enter_action: "select".to_owned(),
            dialog_filter: true,
            dialog_filter_hotkey: String::new(),
            type_to_filter: true,
            double_ctrl: true,
            double_ctrl_interval_ms: DEFAULT_INTERVAL_MS,
            double_ctrl_scope: DOUBLE_CTRL_SCOPES[0].to_owned(),
        }
    }
}

/// UI languages; Chinese is the default.
pub const LANGUAGES: [&str; 2] = ["zh-CN", "en-US"];

fn parse_hotkey(label: &str, value: &str) -> AppResult<tauri_plugin_global_shortcut::Shortcut> {
    if value.trim().is_empty() || value.len() > 128 {
        return Err(AppError::InvalidSetting(format!(
            "{label} must be 1-128 characters"
        )));
    }
    value
        .parse::<tauri_plugin_global_shortcut::Shortcut>()
        .map_err(|error| AppError::InvalidSetting(format!("{label} is invalid: {error}")))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub hotkey: String,
    pub log_level: String,
    pub index_directories: Vec<PathBuf>,
    pub excluded_patterns: Vec<String>,
    pub theme: String,
    pub dpi_percent: u32,
    pub launch_at_startup: bool,
    /// UI language (`zh-CN` default, `en-US`); switched live, no restart.
    pub language: String,
    pub integration: IntegrationSettings,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            hotkey: "Alt+Space".to_owned(),
            log_level: "info".to_owned(),
            index_directories: Vec::new(),
            excluded_patterns: vec![
                "node_modules".to_owned(),
                ".git".to_owned(),
                "$RECYCLE.BIN".to_owned(),
                "System Volume Information".to_owned(),
                "target/debug".to_owned(),
                "target/release".to_owned(),
                "target/preview".to_owned(),
                ".venv".to_owned(),
                "venv".to_owned(),
                "CMakeFiles".to_owned(),
            ],
            theme: "system".to_owned(),
            dpi_percent: 100,
            launch_at_startup: false,
            language: LANGUAGES[0].to_owned(),
            integration: IntegrationSettings::default(),
        }
    }
}

impl AppConfig {
    /// Hotkeys that should be registered, as `(label, chord)`; disabled
    /// integration points contribute nothing.
    pub fn active_hotkeys(&self) -> Vec<(&'static str, &str)> {
        let mut hotkeys = vec![("hotkey", self.hotkey.as_str())];
        let integration = &self.integration;
        if integration.enabled && integration.quick_switch {
            hotkeys.push((
                "quick switch hotkey",
                integration.quick_switch_hotkey.as_str(),
            ));
        }
        if integration.enabled && integration.reverse_switch {
            hotkeys.push((
                "reverse switch hotkey",
                integration.reverse_switch_hotkey.as_str(),
            ));
        }
        // One popup chord serves Explorer (M4.1) and, unless the dialog popup
        // has its own chord, file dialogs (M4.2).
        let explorer = integration.enabled && integration.explorer_filter;
        let dialog = integration.enabled && integration.dialog_filter;
        let dialog_own = dialog && integration.dialog_filter_has_own_hotkey();
        if explorer || (dialog && !dialog_own) {
            hotkeys.push((
                "explorer filter hotkey",
                integration.explorer_filter_hotkey.as_str(),
            ));
        }
        if dialog_own {
            hotkeys.push((
                "dialog filter hotkey",
                integration.dialog_filter_hotkey.as_str(),
            ));
        }
        hotkeys
    }

    pub fn validate(&self) -> AppResult<()> {
        if self.version != SETTINGS_VERSION {
            return Err(AppError::InvalidSetting(format!(
                "unsupported settings version {}",
                self.version
            )));
        }
        if self.hotkey.trim().is_empty() || self.hotkey.len() > 128 {
            return Err(AppError::InvalidSetting(
                "hotkey must be 1-128 characters".into(),
            ));
        }
        let mut seen: Vec<(&str, u32)> = Vec::new();
        for (label, chord) in self.active_hotkeys() {
            let id = parse_hotkey(label, chord)?.id();
            if let Some((other, _)) = seen.iter().find(|(_, existing)| *existing == id) {
                return Err(AppError::InvalidSetting(format!(
                    "{label} conflicts with the {other}"
                )));
            }
            seen.push((label, id));
        }
        for (label, chord) in [
            ("quick switch hotkey", &self.integration.quick_switch_hotkey),
            (
                "reverse switch hotkey",
                &self.integration.reverse_switch_hotkey,
            ),
            (
                "explorer filter hotkey",
                &self.integration.explorer_filter_hotkey,
            ),
        ] {
            parse_hotkey(label, chord)?;
        }
        if !self.integration.dialog_filter_hotkey.trim().is_empty() {
            parse_hotkey(
                "dialog filter hotkey",
                &self.integration.dialog_filter_hotkey,
            )?;
        }
        if !matches!(
            self.integration.filter_enter_action.as_str(),
            "select" | "open"
        ) {
            return Err(AppError::InvalidSetting(format!(
                "unknown filter enter action {}",
                self.integration.filter_enter_action
            )));
        }
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&self.integration.double_ctrl_interval_ms)
        {
            return Err(AppError::InvalidSetting(format!(
                "double_ctrl_interval_ms must be between {MIN_INTERVAL_MS} and {MAX_INTERVAL_MS}"
            )));
        }
        if !DOUBLE_CTRL_SCOPES.contains(&self.integration.double_ctrl_scope.as_str()) {
            return Err(AppError::InvalidSetting(format!(
                "unknown double ctrl scope {}",
                self.integration.double_ctrl_scope
            )));
        }
        if !LANGUAGES.contains(&self.language.as_str()) {
            return Err(AppError::InvalidSetting(format!(
                "unsupported language {}",
                self.language
            )));
        }
        if !matches!(
            self.log_level.as_str(),
            "error" | "warn" | "info" | "debug" | "trace"
        ) {
            return Err(AppError::InvalidSetting(format!(
                "unknown log level {}",
                self.log_level
            )));
        }
        if self
            .index_directories
            .iter()
            .any(|path| path.as_os_str().is_empty())
        {
            return Err(AppError::InvalidSetting(
                "index directory cannot be empty".into(),
            ));
        }
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            return Err(AppError::InvalidSetting(format!(
                "unknown theme {}",
                self.theme
            )));
        }
        if !(75..=200).contains(&self.dpi_percent) {
            return Err(AppError::InvalidSetting(
                "dpi_percent must be between 75 and 200".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub database: PathBuf,
    pub log_dir: PathBuf,
    pub settings: PathBuf,
}

impl AppPaths {
    pub fn discover() -> AppResult<Self> {
        let data_dir = dirs::data_local_dir()
            .ok_or(AppError::NoUserDir("local application data directory"))?
            .join("Listrun");
        Ok(Self::from_data_dir(data_dir))
    }

    pub fn from_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            database: data_dir.join("listrun.sqlite3"),
            log_dir: data_dir.join("logs"),
            settings: data_dir.join("settings.json"),
            data_dir,
        }
    }

    pub fn ensure_dirs(&self) -> AppResult<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(&self.log_dir)?;
        Ok(())
    }

    pub fn is_under_data_dir(&self, path: &Path) -> bool {
        path.starts_with(&self.data_dir)
    }
}

pub fn load(paths: &AppPaths) -> AppResult<AppConfig> {
    if !paths.settings.exists() {
        return Ok(AppConfig::default());
    }
    let contents = std::fs::read_to_string(&paths.settings)?;
    let mut config: AppConfig = serde_json::from_str(&contents)?;
    if config.version == 1 {
        config.version = SETTINGS_VERSION;
        config.theme = "system".into();
        config.dpi_percent = 100;
        save(paths, &config)?;
    }
    config.validate()?;
    Ok(config)
}

pub fn save(paths: &AppPaths, config: &AppConfig) -> AppResult<()> {
    config.validate()?;
    paths.ensure_dirs()?;
    let contents = serde_json::to_string_pretty(config)?;
    std::fs::write(&paths.settings, contents)?;
    Ok(())
}

pub fn write_crash_report(
    paths: &AppPaths,
    kind: &str,
    message: &str,
    context: Option<&str>,
) -> AppResult<PathBuf> {
    paths.ensure_dirs()?;
    let reports = paths.data_dir.join("crash-reports");
    std::fs::create_dir_all(&reports)?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| AppError::State(error.to_string()))?
        .as_secs();
    let path = reports.join(format!("report-{timestamp}.json"));
    let report = serde_json::json!({
        "kind": kind,
        "message": message,
        "context": context,
        "reported_at_unix": timestamp,
    });
    std::fs::write(&path, serde_json::to_vec_pretty(&report)?)?;
    Ok(path)
}

pub fn set_launch_at_startup(enabled: bool) -> AppResult<()> {
    #[cfg(windows)]
    {
        let executable = std::env::current_exe()?;
        let status = if enabled {
            std::process::Command::new("reg")
                .args([
                    "add",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "Listrun",
                    "/t",
                    "REG_SZ",
                    "/d",
                ])
                .arg(executable)
                .arg("/f")
                .status()?
        } else {
            std::process::Command::new("reg")
                .args([
                    "delete",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "Listrun",
                    "/f",
                ])
                .status()?
        };
        if enabled && !status.success() {
            return Err(AppError::State(
                "unable to configure Windows startup".into(),
            ));
        }
    }
    #[cfg(not(windows))]
    let _ = enabled;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        assert!(AppConfig::default().validate().is_ok());
    }

    #[test]
    fn rejects_unknown_theme_and_out_of_range_dpi() {
        let config = AppConfig {
            theme: "solarized".into(),
            ..Default::default()
        };
        assert!(config.validate().is_err());
        let mut config = AppConfig {
            theme: "system".into(),
            ..Default::default()
        };
        config.dpi_percent = 201;
        assert!(config.validate().is_err());
    }

    #[test]
    fn paths_are_deterministic() {
        let paths = AppPaths::from_data_dir("test-data");
        assert_eq!(paths.database, PathBuf::from("test-data/listrun.sqlite3"));
        assert!(paths.is_under_data_dir(Path::new("test-data/logs/app.log")));
    }

    #[test]
    fn integration_defaults_are_on_and_older_settings_gain_them() {
        let defaults = AppConfig::default();
        assert!(defaults.integration.enabled && defaults.integration.quick_switch);
        assert!(defaults.integration.explorer_filter);
        assert_eq!(defaults.integration.filter_enter_action, "select");
        assert_eq!(defaults.active_hotkeys().len(), 4);
        // A version 2 file written by M3 has no integration block.
        let m3: AppConfig =
            serde_json::from_str(r#"{"version":2,"hotkey":"Alt+Space","theme":"dark"}"#).unwrap();
        assert_eq!(m3.integration, IntegrationSettings::default());
        assert!(m3.validate().is_ok());
        // An M4.0 integration block gains the M4.1 fields.
        let m40: AppConfig = serde_json::from_str(
            r#"{"version":2,"integration":{"enabled":true,"quick_switch_hotkey":"Ctrl+Alt+J"}}"#,
        )
        .unwrap();
        assert_eq!(m40.integration.quick_switch_hotkey, "Ctrl+Alt+J");
        assert_eq!(m40.integration.explorer_filter_hotkey, "Ctrl+Alt+F");
        assert!(m40.validate().is_ok());
    }

    #[test]
    fn language_defaults_to_chinese_and_is_validated() {
        assert_eq!(AppConfig::default().language, "zh-CN");
        let older: AppConfig = serde_json::from_str(r#"{"version":2}"#).unwrap();
        assert_eq!(older.language, "zh-CN");
        let english = AppConfig {
            language: "en-US".into(),
            ..Default::default()
        };
        assert!(english.validate().is_ok());
        let unknown = AppConfig {
            language: "fr-FR".into(),
            ..Default::default()
        };
        assert!(unknown.validate().is_err());
    }

    #[test]
    fn explorer_filter_has_its_own_switch_hotkey_and_enter_action() {
        let mut config = AppConfig::default();
        config.integration.explorer_filter_hotkey = "Ctrl+Alt+G".into();
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("conflicts"), "{error}");
        // The dialog popup shares the chord, so both popups must be off to free it.
        config.integration.explorer_filter = false;
        assert!(config.validate().is_err());
        config.integration.dialog_filter = false;
        assert!(config.validate().is_ok());
        assert!(!config
            .active_hotkeys()
            .iter()
            .any(|(label, _)| *label == "explorer filter hotkey"));
        config.integration.filter_enter_action = "delete".into();
        assert!(config.validate().is_err());
        config.integration.filter_enter_action = "open".into();
        config.integration.explorer_filter_hotkey = "Ctrl+Nope".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn dialog_filter_shares_the_popup_hotkey_or_registers_its_own() {
        let labels = |config: &AppConfig| -> Vec<(&'static str, String)> {
            config
                .active_hotkeys()
                .into_iter()
                .filter(|(label, _)| label.contains("filter"))
                .map(|(label, chord)| (label, chord.to_owned()))
                .collect()
        };
        let mut config = AppConfig::default();
        assert!(config.integration.dialog_filter);
        assert!(!config.integration.dialog_filter_has_own_hotkey());
        assert_eq!(
            labels(&config),
            vec![("explorer filter hotkey", "Ctrl+Alt+F".to_owned())]
        );
        // Explorer popup off: the shared chord stays registered for dialogs.
        config.integration.explorer_filter = false;
        assert_eq!(labels(&config).len(), 1);
        // The same chord spelled differently is still shared.
        config.integration.dialog_filter_hotkey = "control+alt+f".into();
        assert!(!config.integration.dialog_filter_has_own_hotkey());
        // An own chord replaces the shared one when the Explorer popup is off...
        config.integration.dialog_filter_hotkey = "Ctrl+Alt+D".into();
        assert!(config.integration.dialog_filter_has_own_hotkey());
        assert_eq!(
            labels(&config),
            vec![("dialog filter hotkey", "Ctrl+Alt+D".to_owned())]
        );
        // ...and joins it when both popups are on.
        config.integration.explorer_filter = true;
        assert_eq!(labels(&config).len(), 2);
        assert!(config.validate().is_ok());
        config.integration.dialog_filter_hotkey = "Ctrl+Alt+G".into();
        assert!(config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("conflicts"));
        // Invalid even while switched off, so it can be switched back on.
        config.integration.dialog_filter = false;
        config.integration.dialog_filter_hotkey = "Ctrl+Nope".into();
        assert!(config.validate().is_err());
        // An M4.1 settings file gains the M4.2 fields.
        let m41: AppConfig =
            serde_json::from_str(r#"{"version":2,"integration":{"explorer_filter":false}}"#)
                .unwrap();
        assert!(m41.integration.dialog_filter);
        assert_eq!(m41.integration.dialog_filter_hotkey, "");
        assert!(m41.validate().is_ok());
    }

    #[test]
    fn type_to_filter_is_on_by_default_and_needs_a_popup() {
        let defaults = IntegrationSettings::default();
        assert!(defaults.type_to_filter);
        assert!(defaults.type_trigger_wanted(), "hook on by default");
        // An M4.2 settings file gains the switch, on.
        let m42: AppConfig =
            serde_json::from_str(r#"{"version":2,"integration":{"dialog_filter_hotkey":""}}"#)
                .unwrap();
        assert!(m42.integration.type_to_filter);
        // A saved "off" stays off.
        let off: AppConfig =
            serde_json::from_str(r#"{"version":2,"integration":{"type_to_filter":false}}"#)
                .unwrap();
        assert!(!off.integration.type_trigger_wanted());
        let mut settings = IntegrationSettings::default();
        assert!(settings.type_trigger_wanted());
        settings.explorer_filter = false;
        assert!(settings.type_trigger_wanted(), "dialogs still use it");
        settings.dialog_filter = false;
        assert!(!settings.type_trigger_wanted(), "no popup to open");
        settings.explorer_filter = true;
        settings.enabled = false;
        assert!(!settings.type_trigger_wanted(), "master switch");
        settings.enabled = true;
        settings.type_to_filter = false;
        assert!(!settings.type_trigger_wanted(), "own switch");
        // The switch registers no hotkey.
        let config = AppConfig {
            integration: IntegrationSettings {
                type_to_filter: false,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            config.active_hotkeys(),
            AppConfig::default().active_hotkeys()
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn double_ctrl_is_on_by_default_validated_and_shares_the_hook() {
        let defaults = IntegrationSettings::default();
        assert!(defaults.double_ctrl);
        assert_eq!(defaults.double_ctrl_interval_ms, 300);
        assert_eq!(defaults.double_ctrl_scope, "global");
        assert!(!defaults.double_ctrl_file_windows_only());
        assert_eq!(
            defaults.hook_features(),
            HookFeatures {
                typed: true,
                double_ctrl_ms: Some(300)
            },
            "one hook serves both by default"
        );
        // Both switches off: back to zero hooks.
        let off = IntegrationSettings {
            type_to_filter: false,
            double_ctrl: false,
            ..Default::default()
        };
        assert_eq!(off.hook_features(), HookFeatures::default(), "no hook");
        assert!(!off.hook_features().any());
        // An M4.3 settings file gains the M4.4 fields, on.
        let m43: AppConfig =
            serde_json::from_str(r#"{"version":2,"integration":{"type_to_filter":false}}"#)
                .unwrap();
        assert!(m43.integration.double_ctrl);
        assert_eq!(
            m43.integration.hook_features(),
            HookFeatures {
                typed: false,
                double_ctrl_ms: Some(300)
            }
        );
        // The four switch combinations of the one hook.
        let combos = [(false, false), (true, false), (false, true), (true, true)];
        for (typed, double) in combos {
            let settings = IntegrationSettings {
                type_to_filter: typed,
                double_ctrl: double,
                double_ctrl_interval_ms: 450,
                ..Default::default()
            };
            let features = settings.hook_features();
            assert_eq!(features.typed, typed);
            assert_eq!(features.double_ctrl_ms, double.then_some(450));
            assert_eq!(features.any(), typed || double);
        }
        // It opens the quick switch, so it needs that and the master switch.
        let mut settings = IntegrationSettings {
            double_ctrl: true,
            ..Default::default()
        };
        assert!(settings.double_ctrl_wanted());
        settings.quick_switch = false;
        assert!(!settings.double_ctrl_wanted());
        settings.quick_switch = true;
        settings.enabled = false;
        assert!(!settings.double_ctrl_wanted());
        assert!(!settings.hook_features().any(), "master switch");
        // Interval 100–600 ms and a known scope; no hotkey is registered.
        let mut config = AppConfig {
            integration: IntegrationSettings {
                double_ctrl: true,
                double_ctrl_scope: "file_windows".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(config.validate().is_ok());
        assert!(config.integration.double_ctrl_file_windows_only());
        assert_eq!(
            config.active_hotkeys(),
            AppConfig::default().active_hotkeys()
        );
        for (interval, valid) in [(99, false), (100, true), (600, true), (601, false)] {
            config.integration.double_ctrl_interval_ms = interval;
            assert_eq!(config.validate().is_ok(), valid, "{interval}");
        }
        config.integration.double_ctrl_interval_ms = 300;
        config.integration.double_ctrl_scope = "explorer".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn rejects_conflicting_or_invalid_integration_hotkeys() {
        let mut config = AppConfig::default();
        config.integration.quick_switch_hotkey = "alt+space".into();
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("conflicts"), "{error}");

        config.integration.quick_switch_hotkey = "Control+Alt+G".into();
        config.integration.reverse_switch_hotkey = "ctrl+alt+g".into();
        assert!(config.validate().is_err());

        // Disabled integration points neither register nor conflict...
        config.integration.reverse_switch = false;
        assert!(config.validate().is_ok());
        assert_eq!(config.active_hotkeys().len(), 3);
        config.integration.enabled = false;
        assert_eq!(config.active_hotkeys(), vec![("hotkey", "Alt+Space")]);
        // ...but must still parse so they can be switched back on.
        config.integration.reverse_switch_hotkey = "Ctrl+Nope".into();
        assert!(config.validate().is_err());
    }
}
