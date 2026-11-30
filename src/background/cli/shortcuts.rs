use std::sync::atomic::{AtomicBool, Ordering};

use seelen_core::{
    handlers::SeelenEvent,
    state::shortcuts::{
        ResolvedShortcut, SCREENSHOT_SHORTCUT, resolve_shortcuts, system_shortcut_declarations,
    },
};
use slu_ipc::messages::SvcAction;

use crate::{
    app::emit_to_webviews,
    cli::ServicePipe,
    error::{Result, ResultLogExt},
    resources::RESOURCES,
    state::FULL_STATE,
    windows_api::event_window::set_screenshot_shortcut,
};

pub static SHORTCUTS_PAUSED: AtomicBool = AtomicBool::new(false);

pub fn toggle_pause() -> Result<()> {
    let was_paused = SHORTCUTS_PAUSED.fetch_xor(true, Ordering::SeqCst);
    let now_paused = !was_paused;
    if now_paused {
        send_pause_only()?;
    } else {
        send_all()?;
    }
    emit_to_webviews(SeelenEvent::ShortcutsPaused, now_paused);
    Ok(())
}

pub fn set_shortcuts(mut shortcuts: Vec<ResolvedShortcut>) -> Result<()> {
    // The screenshot key is registered with Windows so applications such as QQ
    // can keep using a combination they have already registered.
    let screenshot_keys = shortcuts
        .iter()
        .find(|shortcut| shortcut.command == [SCREENSHOT_SHORTCUT])
        .map(|shortcut| shortcut.keys.as_slice())
        .unwrap_or_default();
    set_screenshot_shortcut(screenshot_keys, &shortcuts).log_error();
    shortcuts.retain(|shortcut| shortcut.command != [SCREENSHOT_SHORTCUT]);
    ServicePipe::request(SvcAction::SetShortcuts(shortcuts))
}

fn send_all() -> Result<()> {
    let state = FULL_STATE.load();
    let widgets = RESOURCES.widgets();
    let widget_refs: Vec<_> = widgets.iter().map(|w| w.as_ref()).collect();
    let (resolved, _) = resolve_shortcuts(&state.settings, &widget_refs);
    set_shortcuts(resolved)
}

fn send_pause_only() -> Result<()> {
    let state = FULL_STATE.load();
    let decls = system_shortcut_declarations();
    let shortcuts = decls
        .iter()
        .find(|d| d.id == "shortcuts-pause-toggle")
        .and_then(|d| {
            let keys = state
                .settings
                .shortcuts
                .shortcuts
                .get("shortcuts-pause-toggle")
                .cloned()
                .unwrap_or_else(|| d.default_keys.clone());
            if keys.is_empty() {
                None
            } else {
                Some(ResolvedShortcut {
                    command: d.command.clone(),
                    keys,
                })
            }
        })
        .into_iter()
        .collect();
    set_shortcuts(shortcuts)
}
