//! Triggers of the M4 integration.
//!
//! Global hotkeys (M0 global-shortcut service) are mapped to actions here.
//! The plugin's builder-level handler receives *every* registered shortcut,
//! so each chord is registered without its own handler and dispatched here by
//! shortcut id: one chord, one action. No keyboard hook is involved —
//! `RegisterHotKey` only ever reports the configured chords.
//!
//! [`typed`] holds the only keyboard hook of the repository, shared by the
//! optional M4.3 type-to-filter trigger and the optional M4.4 double-Ctrl
//! trigger (both on by default, each with its own switch); [`double_ctrl`] is
//! the M4.4 Ctrl state machine it feeds.

pub mod double_ctrl;
pub mod typed;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use std::sync::Mutex;
use tauri_plugin_global_shortcut::Shortcut;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyAction {
    ToggleSearch,
    QuickSwitch,
    ReverseSwitch,
    /// The filter popup chord: Explorer (M4.1) and, when shared, file dialogs.
    ExplorerFilter,
    /// The file-dialog popup's own chord (M4.2), when one is configured.
    DialogFilter,
}

/// Chords the configuration wants registered.
pub fn desired(config: &AppConfig) -> AppResult<Vec<(HotkeyAction, Shortcut)>> {
    config
        .active_hotkeys()
        .into_iter()
        .map(|(label, chord)| {
            let action = match label {
                "hotkey" => HotkeyAction::ToggleSearch,
                "quick switch hotkey" => HotkeyAction::QuickSwitch,
                "explorer filter hotkey" => HotkeyAction::ExplorerFilter,
                "dialog filter hotkey" => HotkeyAction::DialogFilter,
                _ => HotkeyAction::ReverseSwitch,
            };
            chord
                .parse::<Shortcut>()
                .map(|shortcut| (action, shortcut))
                .map_err(|error| AppError::InvalidSetting(format!("{label} is invalid: {error}")))
        })
        .collect()
}

/// Minimal registration change between two binding sets: unchanged chords
/// stay registered (only their action may change), the rest is swapped.
pub fn plan(
    current: &[(HotkeyAction, Shortcut)],
    next: &[(HotkeyAction, Shortcut)],
) -> (Vec<Shortcut>, Vec<Shortcut>) {
    let unregister = current
        .iter()
        .filter(|(_, shortcut)| !next.iter().any(|(_, other)| other.id() == shortcut.id()))
        .map(|(_, shortcut)| *shortcut)
        .collect();
    let register = next
        .iter()
        .filter(|(_, shortcut)| !current.iter().any(|(_, other)| other.id() == shortcut.id()))
        .map(|(_, shortcut)| *shortcut)
        .collect();
    (unregister, register)
}

/// Registers chords with the OS (abstracted for tests).
pub trait Registrar {
    fn register(&self, shortcut: Shortcut) -> Result<(), String>;
    fn unregister(&self, shortcut: Shortcut);
}

/// Shortcut id → action, shared with the plugin handler.
#[derive(Default)]
pub struct HotkeyRegistry {
    bindings: Mutex<Vec<(HotkeyAction, Shortcut)>>,
}

impl HotkeyRegistry {
    pub fn action_for(&self, shortcut: &Shortcut) -> Option<HotkeyAction> {
        self.lock()
            .iter()
            .find(|(_, bound)| bound.id() == shortcut.id())
            .map(|(action, _)| *action)
    }

    pub fn bindings(&self) -> Vec<(HotkeyAction, Shortcut)> {
        self.lock().clone()
    }

    /// Moves the OS registrations to `config`. On any failure every change is
    /// rolled back, so the previous hotkeys keep working.
    pub fn apply(&self, registrar: &dyn Registrar, config: &AppConfig) -> AppResult<()> {
        let next = desired(config)?;
        let mut bindings = self.lock();
        let (unregister, register) = plan(&bindings, &next);
        for shortcut in &unregister {
            registrar.unregister(*shortcut);
        }
        let mut registered = Vec::new();
        for shortcut in &register {
            if let Err(error) = registrar.register(*shortcut) {
                for done in registered {
                    registrar.unregister(done);
                }
                for shortcut in &unregister {
                    let _ = registrar.register(*shortcut);
                }
                return Err(AppError::InvalidSetting(format!(
                    "hotkey registration failed for {}: {error}",
                    shortcut.into_string()
                )));
            }
            registered.push(*shortcut);
        }
        *bindings = next;
        Ok(())
    }

    /// Startup variant: registers what it can and reports each failure,
    /// instead of refusing the whole configuration.
    pub fn apply_best_effort(&self, registrar: &dyn Registrar, config: &AppConfig) -> Vec<String> {
        let Ok(next) = desired(config) else {
            return vec!["invalid hotkey configuration".into()];
        };
        let mut failures = Vec::new();
        let mut active = Vec::new();
        for (action, shortcut) in next {
            match registrar.register(shortcut) {
                Ok(()) => active.push((action, shortcut)),
                Err(error) => failures.push(format!("{action:?}: {error}")),
            }
        }
        *self.lock() = active;
        failures
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(HotkeyAction, Shortcut)>> {
        match self.bindings.lock() {
            Ok(bindings) => bindings,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Registrar backed by the Tauri global-shortcut plugin.
pub struct PluginRegistrar<'a, R: tauri::Runtime>(pub &'a tauri::AppHandle<R>);

impl<R: tauri::Runtime> Registrar for PluginRegistrar<'_, R> {
    fn register(&self, shortcut: Shortcut) -> Result<(), String> {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;
        self.0
            .global_shortcut()
            .register(shortcut)
            .map_err(|error| error.to_string())
    }

    fn unregister(&self, shortcut: Shortcut) {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;
        let _ = self.0.global_shortcut().unregister(shortcut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::IntegrationSettings;

    /// Records OS registrations; chords in `taken` fail like a hotkey
    /// already owned by another application.
    #[derive(Default)]
    struct FakeOs {
        taken: Vec<u32>,
        registered: Mutex<Vec<u32>>,
    }

    impl Registrar for FakeOs {
        fn register(&self, shortcut: Shortcut) -> Result<(), String> {
            if self.taken.contains(&shortcut.id()) {
                return Err("already registered".into());
            }
            self.registered.lock().unwrap().push(shortcut.id());
            Ok(())
        }
        fn unregister(&self, shortcut: Shortcut) {
            self.registered
                .lock()
                .unwrap()
                .retain(|id| *id != shortcut.id());
        }
    }

    fn id(chord: &str) -> u32 {
        chord.parse::<Shortcut>().unwrap().id()
    }

    #[test]
    fn each_chord_dispatches_exactly_one_action() {
        let registry = HotkeyRegistry::default();
        let os = FakeOs::default();
        registry.apply(&os, &AppConfig::default()).unwrap();
        let quick: Shortcut = "ctrl+alt+g".parse().unwrap();
        let toggle: Shortcut = "Alt+Space".parse().unwrap();
        assert_eq!(registry.action_for(&quick), Some(HotkeyAction::QuickSwitch));
        assert_eq!(
            registry.action_for(&toggle),
            Some(HotkeyAction::ToggleSearch)
        );
        assert_eq!(
            registry.action_for(&"Ctrl+Alt+Shift+G".parse().unwrap()),
            Some(HotkeyAction::ReverseSwitch)
        );
        assert_eq!(
            registry.action_for(&"Ctrl+Alt+F".parse().unwrap()),
            Some(HotkeyAction::ExplorerFilter)
        );
        assert_eq!(registry.action_for(&"Ctrl+K".parse().unwrap()), None);
        assert_eq!(os.registered.lock().unwrap().len(), 4);
    }

    #[test]
    fn master_switch_unregisters_integration_hotkeys_live() {
        let registry = HotkeyRegistry::default();
        let os = FakeOs::default();
        registry.apply(&os, &AppConfig::default()).unwrap();
        let mut config = AppConfig::default();
        config.integration.enabled = false;
        registry.apply(&os, &config).unwrap();
        assert_eq!(*os.registered.lock().unwrap(), vec![id("Alt+Space")]);
        assert_eq!(registry.bindings().len(), 1);
        registry.apply(&os, &AppConfig::default()).unwrap();
        assert_eq!(os.registered.lock().unwrap().len(), 4);
        // The M4.1 popup has its own runtime switch; the M4.2 dialog popup
        // shares its chord, so the chord goes only when both are off.
        config = AppConfig::default();
        config.integration.explorer_filter = false;
        registry.apply(&os, &config).unwrap();
        assert_eq!(os.registered.lock().unwrap().len(), 4);
        config.integration.dialog_filter = false;
        registry.apply(&os, &config).unwrap();
        assert_eq!(os.registered.lock().unwrap().len(), 3);
        assert_eq!(registry.action_for(&"Ctrl+Alt+F".parse().unwrap()), None);
    }

    #[test]
    fn dialog_popup_can_have_its_own_chord() {
        let registry = HotkeyRegistry::default();
        let os = FakeOs::default();
        let mut config = AppConfig::default();
        config.integration.dialog_filter_hotkey = "Ctrl+Alt+D".into();
        registry.apply(&os, &config).unwrap();
        assert_eq!(os.registered.lock().unwrap().len(), 5);
        assert_eq!(
            registry.action_for(&"Ctrl+Alt+D".parse().unwrap()),
            Some(HotkeyAction::DialogFilter)
        );
        assert_eq!(
            registry.action_for(&"Ctrl+Alt+F".parse().unwrap()),
            Some(HotkeyAction::ExplorerFilter)
        );
        // Switching the dialog popup off releases only its own chord.
        config.integration.dialog_filter = false;
        registry.apply(&os, &config).unwrap();
        assert_eq!(os.registered.lock().unwrap().len(), 4);
        assert_eq!(registry.action_for(&"Ctrl+Alt+D".parse().unwrap()), None);
    }

    #[test]
    fn changing_one_chord_touches_only_that_registration() {
        let current = desired(&AppConfig::default()).unwrap();
        let mut config = AppConfig::default();
        config.integration.quick_switch_hotkey = "Ctrl+Alt+J".into();
        let next = desired(&config).unwrap();
        let (unregister, register) = plan(&current, &next);
        assert_eq!(
            unregister.iter().map(Shortcut::id).collect::<Vec<_>>(),
            vec![id("Ctrl+Alt+G")]
        );
        assert_eq!(
            register.iter().map(Shortcut::id).collect::<Vec<_>>(),
            vec![id("Ctrl+Alt+J")]
        );
    }

    #[test]
    fn failed_registration_rolls_back_to_the_previous_hotkeys() {
        let registry = HotkeyRegistry::default();
        let os = FakeOs {
            taken: vec![id("Ctrl+Alt+J")],
            ..Default::default()
        };
        registry.apply(&os, &AppConfig::default()).unwrap();
        let config = AppConfig {
            hotkey: "Alt+Q".into(),
            integration: IntegrationSettings {
                quick_switch_hotkey: "Ctrl+Alt+J".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let error = registry.apply(&os, &config).unwrap_err();
        assert_eq!(error.kind(), "invalid_setting");
        let mut registered = os.registered.lock().unwrap().clone();
        registered.sort();
        let mut expected = vec![
            id("Alt+Space"),
            id("Ctrl+Alt+G"),
            id("Ctrl+Alt+Shift+G"),
            id("Ctrl+Alt+F"),
        ];
        expected.sort();
        assert_eq!(registered, expected);
        assert_eq!(
            registry.action_for(&"Alt+Space".parse().unwrap()),
            Some(HotkeyAction::ToggleSearch)
        );
    }

    #[test]
    fn startup_keeps_the_hotkeys_that_could_be_registered() {
        let registry = HotkeyRegistry::default();
        let os = FakeOs {
            taken: vec![id("Ctrl+Alt+G")],
            ..Default::default()
        };
        let failures = registry.apply_best_effort(&os, &AppConfig::default());
        assert_eq!(failures.len(), 1);
        assert_eq!(registry.bindings().len(), 3);
        assert_eq!(registry.action_for(&"Ctrl+Alt+G".parse().unwrap()), None);
    }
}
