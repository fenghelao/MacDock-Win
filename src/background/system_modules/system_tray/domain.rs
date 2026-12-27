use std::{collections::HashMap, path::Path};

use seelen_core::system_state::{SysTrayIcon, SystrayIconAction};
use serde::{Deserialize, Serialize};
use slu_ipc::messages::Win32TrayEvent;

use crate::error::Result;

/// OS contract of the system tray (notification area icons) module.
pub trait SystemTraySystem: Sized + Send + Sync {
    /// Builds the native struct. Never fails: no OS calls here, resources are acquired in `init`.
    fn create() -> Self;

    /// Starts tracking the icons, reporting changes through `on_event`.
    /// Called once; the tracking lives as long as `self`.
    fn init<F>(&mut self, on_event: F) -> Result<()>
    where
        F: Fn(SystemTrayEvent) + Send + Sync + 'static;

    /// Applies an icon change reported by the tray hook (through the service IPC).
    fn handle_hook_event(&self, event: Win32TrayEvent);

    /// Removes the icons whose owner died without removing them.
    /// Returns whether any was removed (not reported as an event).
    fn prune_dead_icons(&self) -> bool;

    /// Live icons, unsorted and without the user settings applied (see `apply_configs`).
    fn icons(&self) -> Vec<SysTrayIcon>;

    fn send_action(&self, session_id: &str, action: &SystrayIconAction) -> Result<()>;

    /// Pinned state and order the OS kept for the icons, in display order. Only read once,
    /// to import them when Seelen has no settings stored yet.
    fn legacy_icon_configs(&self) -> Result<Vec<TrayIconConfig>>;
}

#[derive(Debug, Clone)]
pub enum SystemTrayEvent {
    Changed,
}

/// User settings of an icon, persisted by Seelen. The position of the config in the
/// stored list is the position of the icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayIconConfig {
    /// See `TrayIconConfig::key_for`.
    pub key: String,
    /// Shown directly on the toolbar, otherwise only in the tray popup.
    #[serde(default)]
    pub is_promoted: bool,
}

impl TrayIconConfig {
    /// Persistent key of an icon, normalized so versioned install folders (e.g. Feishu,
    /// Electron `app-x.y.z`, DingTalk `current_new`, WPS `x.y.z`) and bundled `listrun.exe`
    /// keep their pinned state across updates.
    pub fn key_for(
        executable_path: &Path,
        uid: Option<u32>,
        guid: Option<uuid::Uuid>,
    ) -> Option<String> {
        if let Some(guid) = guid {
            return Some(guid.to_string().to_lowercase());
        }
        let uid = uid?;
        let exe = normalize_tray_executable(executable_path)?;
        Some(format!("{exe}::{uid}"))
    }

    pub fn key_of(icon: &SysTrayIcon) -> Option<String> {
        Self::key_for(&icon.executable_path, icon.uid, icon.guid)
    }
}

/// Normalizes an executable path for persistent tray-icon pinning keys.
pub fn normalize_tray_executable(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy().to_lowercase().replace('/', "\\");
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    let trimmed = stripped.trim_end_matches('\\');
    if trimmed.is_empty() {
        return None;
    }

    let is_unc = trimmed.starts_with(r"\\");
    let parts: Vec<&str> = trimmed
        .trim_start_matches('\\')
        .split('\\')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }

    let file_name = *parts.last()?;
    if file_name == "listrun.exe" {
        return Some("listrun.exe".to_string());
    }

    if parts.len() == 1 {
        return Some(file_name.to_string());
    }

    let mut normalized: Vec<&str> = Vec::with_capacity(parts.len());
    normalized.push(parts[0]);
    for &segment in &parts[1..(parts.len() - 1)] {
        if is_versioned_app_dir(segment) {
            normalized.push("app");
        } else if segment == "current_new" && normalized.last() == Some(&"main") {
            normalized.push("current");
        } else if is_pure_dotted_version(segment) {
            continue;
        } else {
            normalized.push(segment);
        }
    }
    normalized.push(file_name);

    let joined = normalized.join("\\");
    if is_unc {
        Some(format!(r"\\{joined}"))
    } else {
        Some(joined)
    }
}

fn is_versioned_app_dir(segment: &str) -> bool {
    let rest = segment
        .strip_prefix("app.")
        .or_else(|| segment.strip_prefix("app-"));
    let Some(rest) = rest else {
        return false;
    };
    let rest = rest.strip_prefix('v').unwrap_or(rest);
    rest.as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_digit())
}

fn is_pure_dotted_version(segment: &str) -> bool {
    segment.contains('.')
        && segment
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// Normalizes a persisted tray-icon config key (`<exe>::<uid>` or `<guid>`).
pub fn normalize_config_key(raw_key: &str) -> String {
    if let Some((exe, uid)) = raw_key.rsplit_once("::")
        && !uid.is_empty()
        && uid.chars().all(|c| c.is_ascii_digit())
        && let Some(norm_exe) = normalize_tray_executable(Path::new(exe))
    {
        return format!("{norm_exe}::{uid}");
    }
    raw_key.trim().to_lowercase()
}

/// Normalizes and deduplicates persisted tray-icon configs in place.
/// Returns `true` when any key changed or duplicate entries were merged.
pub fn normalize_configs(configs: &mut Vec<TrayIconConfig>) -> bool {
    let mut changed = false;
    let mut merged: Vec<TrayIconConfig> = Vec::with_capacity(configs.len());
    let mut index_by_key: HashMap<String, usize> = HashMap::with_capacity(configs.len());

    for config in configs.drain(..) {
        let key = normalize_config_key(&config.key);
        if key != config.key {
            changed = true;
        }
        if let Some(&existing_index) = index_by_key.get(&key) {
            merged[existing_index].is_promoted |= config.is_promoted;
            changed = true;
        } else {
            index_by_key.insert(key.clone(), merged.len());
            merged.push(TrayIconConfig {
                key,
                is_promoted: config.is_promoted,
            });
        }
    }

    *configs = merged;
    changed
}

/// Applies the user settings over the icons: sets their key and pinned state, and sorts them
/// as stored. Icons without settings are not pinned and go at the end, sorted by key.
pub fn apply_configs(icons: &mut [SysTrayIcon], configs: &[TrayIconConfig]) {
    let positions: HashMap<&str, usize> = configs
        .iter()
        .enumerate()
        .map(|(position, config)| (config.key.as_str(), position))
        .collect();

    for icon in icons.iter_mut() {
        if icon.key.is_none() {
            icon.key = TrayIconConfig::key_of(icon);
        }
        icon.is_promoted = icon
            .key
            .as_deref()
            .and_then(|key| positions.get(key))
            .is_some_and(|position| configs[*position].is_promoted);
    }

    let position = |icon: &SysTrayIcon| {
        icon.key
            .as_deref()
            .and_then(|key| positions.get(key).copied())
            .unwrap_or(usize::MAX)
    };
    icons.sort_by(|a, b| {
        position(a)
            .cmp(&position(b))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
}

/// Sets the pinned state of the key, adding its config at the end if missing.
pub fn set_promoted(configs: &mut Vec<TrayIconConfig>, key: &str, promoted: bool) {
    match configs.iter_mut().find(|config| config.key == key) {
        Some(config) => config.is_promoted = promoted,
        None => configs.push(TrayIconConfig {
            key: key.to_string(),
            is_promoted: promoted,
        }),
    }
}

/// Sorts the configs following the sequence of `keys` without overriding the others: the
/// slots occupied by the given keys are refilled in the order of `keys`, every other config
/// keeps its position. Keys without config are added at the end first, repeated keys are ignored.
pub fn reorder_configs(configs: &mut Vec<TrayIconConfig>, keys: &[String]) {
    let mut sorted: Vec<&String> = Vec::with_capacity(keys.len());
    for key in keys {
        if !sorted.contains(&key) {
            sorted.push(key);
        }
    }

    for key in &sorted {
        if !configs.iter().any(|config| &config.key == *key) {
            configs.push(TrayIconConfig {
                key: key.to_string(),
                is_promoted: false,
            });
        }
    }

    let slots: Vec<usize> = configs
        .iter()
        .enumerate()
        .filter(|(_, config)| sorted.contains(&&config.key))
        .map(|(index, _)| index)
        .collect();
    let mut by_key: HashMap<String, TrayIconConfig> = slots
        .iter()
        .map(|index| (configs[*index].key.clone(), configs[*index].clone()))
        .collect();
    for (index, key) in slots.into_iter().zip(sorted) {
        if let Some(config) = by_key.remove(key) {
            configs[index] = config;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn configs(list: &[(&str, bool)]) -> Vec<TrayIconConfig> {
        list.iter()
            .map(|(key, is_promoted)| TrayIconConfig {
                key: key.to_string(),
                is_promoted: *is_promoted,
            })
            .collect()
    }

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn icon(session_id: &str, exe: &str, uid: u32) -> SysTrayIcon {
        SysTrayIcon {
            session_id: session_id.to_string(),
            key: None,
            executable_path: PathBuf::from(exe),
            uid: Some(uid),
            window_handle: None,
            guid: None,
            tooltip: String::new(),
            icon_handle: None,
            icon_path: None,
            icon_image_hash: None,
            is_glyph: false,
            callback_message: None,
            version: None,
            is_visible: true,
            is_promoted: false,
        }
    }

    #[test]
    fn key_prefers_guid_and_ignores_path_case() {
        let guid = uuid::Uuid::from_u128(1);
        assert_eq!(
            TrayIconConfig::key_for(Path::new("C:\\App.exe"), Some(3), Some(guid)),
            Some(guid.to_string())
        );
        assert_eq!(
            TrayIconConfig::key_for(Path::new("C:\\Apps\\QQ.exe"), Some(3), None),
            Some("c:\\apps\\qq.exe::3".to_string())
        );
        assert_eq!(TrayIconConfig::key_for(Path::new(""), Some(3), None), None);
        assert_eq!(
            TrayIconConfig::key_for(Path::new("C:\\App.exe"), None, None),
            None
        );
    }

    #[test]
    fn applies_settings_and_sorts_unknown_icons_last() {
        let mut icons = vec![
            icon("unknown", "c:\\z.exe", 1),
            icon("b", "c:\\b.exe", 1),
            icon("a", "c:\\a.exe", 1),
            icon("b2", "c:\\b.exe", 1),
        ];
        apply_configs(
            &mut icons,
            &configs(&[("c:\\a.exe::1", false), ("c:\\b.exe::1", true)]),
        );

        let order: Vec<&str> = icons.iter().map(|i| i.session_id.as_str()).collect();
        assert_eq!(order, ["a", "b", "b2", "unknown"]);
        let promoted: Vec<bool> = icons.iter().map(|i| i.is_promoted).collect();
        assert_eq!(promoted, [false, true, true, false]);
        assert_eq!(icons[3].key.as_deref(), Some("c:\\z.exe::1"));
    }

    #[test]
    fn sets_promoted_adding_missing_config() {
        let mut list = configs(&[("a", false)]);
        set_promoted(&mut list, "a", true);
        set_promoted(&mut list, "b", true);
        assert_eq!(list, configs(&[("a", true), ("b", true)]));
    }

    #[test]
    fn reorders_only_given_keys_in_place() {
        let mut list = configs(&[("a", false), ("b", true), ("c", false), ("d", false)]);
        reorder_configs(&mut list, &keys(&["d", "b", "d"]));
        assert_eq!(
            list,
            configs(&[("a", false), ("d", false), ("c", false), ("b", true)])
        );
    }

    #[test]
    fn reorder_adds_missing_keys_at_the_end() {
        let mut list = configs(&[("a", false), ("b", false)]);
        reorder_configs(&mut list, &keys(&["x", "a"]));
        assert_eq!(list, configs(&[("x", false), ("b", false), ("a", false)]));
    }

    #[test]
    fn normalizes_versioned_app_dirs_and_listrun_keys() {
        assert_eq!(
            TrayIconConfig::key_for(
                Path::new(
                    r"C:\Users\Admin\AppData\Local\Feishu\app.20261222-032044-238Z\Feishu.exe"
                ),
                Some(1000),
                None,
            ),
            Some(r"c:\users\admin\appdata\local\feishu\app\feishu.exe::1000".to_string())
        );
        assert_eq!(
            TrayIconConfig::key_for(
                Path::new(
                    r"C:\Users\Admin\AppData\Local\AnthropicClaude\app-19.39161.4\claude.exe"
                ),
                Some(3),
                None,
            ),
            Some(r"c:\users\admin\appdata\local\anthropicclaude\app\claude.exe::3".to_string())
        );
        assert_eq!(
            TrayIconConfig::key_for(
                Path::new(r"C:\Program Files (x86)\DingDing\main\current_new\DingTalk.exe"),
                Some(1000),
                None,
            ),
            Some(r"c:\program files (x86)\dingding\main\current\dingtalk.exe::1000".to_string())
        );
        assert_eq!(
            TrayIconConfig::key_for(
                Path::new(
                    r"D:\Program Files (x86)\WPS Office\12.1.0.29681\office6\wpscloudsvr.exe"
                ),
                Some(0),
                None,
            ),
            Some(r"d:\program files (x86)\wps office\office6\wpscloudsvr.exe::0".to_string())
        );
        assert_eq!(
            TrayIconConfig::key_for(
                Path::new(r"D:\Program Files\ListRun\listrun.exe"),
                Some(2),
                None
            ),
            Some("listrun.exe::2".to_string())
        );
        assert_eq!(
            TrayIconConfig::key_for(
                Path::new(r"C:\Program Files\fenghelao\MacDock-Win\listrun.exe"),
                Some(2),
                None,
            ),
            Some("listrun.exe::2".to_string())
        );
    }

    #[test]
    fn normalize_configs_merges_duplicates_preserving_slot_and_pin_state() {
        let mut list = configs(&[
            (
                r"C:\Users\Admin\AppData\Local\AnthropicClaude\app-1.0.0\claude.exe::3",
                false,
            ),
            (r"D:\Program Files\Weixin\Weixin.exe::0", true),
            (
                r"C:\Users\Admin\AppData\Local\AnthropicClaude\app-2.0.0\claude.exe::3",
                true,
            ),
        ]);
        assert!(normalize_configs(&mut list));
        assert_eq!(
            list,
            configs(&[
                (
                    r"c:\users\admin\appdata\local\anthropicclaude\app\claude.exe::3",
                    true
                ),
                (r"d:\program files\weixin\weixin.exe::0", true),
            ])
        );
        assert!(!normalize_configs(&mut list));
    }
}
