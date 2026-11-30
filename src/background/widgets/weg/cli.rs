pub use slu_ipc::commands::WegCli;
use slu_ipc::commands::WegCommand;

use seelen_core::{
    state::{WegItem, WegItemData},
    system_state::{RelaunchArguments, UserAppWindow},
};

use crate::{
    error::Result,
    platform::{
        shell,
        window::{Window, WindowState},
    },
    state::WEG_ITEMS_MANAGER,
    system_modules::apps::UserAppsManager,
};

pub fn process(cmd: WegCli) -> Result<()> {
    #[allow(irrefutable_let_patterns)]
    if let WegCommand::ForegroundOrRunApp { index } = cmd.subcommand {
        let weg_items = WEG_ITEMS_MANAGER.get();

        let all_items: Vec<&WegItem> = weg_items
            .left
            .iter()
            .chain(weg_items.center.iter())
            .chain(weg_items.right.iter())
            .filter(|item| matches!(item, WegItem::AppOrFile(_)))
            .collect();

        if all_items.len() <= index {
            return Ok(());
        }

        let WegItem::AppOrFile(inner_data) = all_items[index] else {
            return Ok(());
        };

        let interactables = UserAppsManager::instance().interactable_windows.to_vec();
        let windows = get_windows_for_item(inner_data, &interactables);

        if windows.is_empty() {
            let command = inner_data
                .relaunch
                .as_ref()
                .map(|r| r.command.clone())
                .unwrap_or_else(|| inner_data.path.to_string_lossy().to_string());
            let args = inner_data
                .relaunch
                .as_ref()
                .and_then(|r| r.args.as_ref())
                .map(|a| a.to_string());
            let working_dir = inner_data
                .relaunch
                .as_ref()
                .and_then(|r| r.working_dir.clone());
            shell::execute(&command, args.as_deref(), working_dir.as_deref(), false)?;
        } else {
            let focused = windows
                .iter()
                .find(|w| Window::from(w.id.handle).is_focused());
            if let Some(w) = focused {
                Window::from(w.id.handle).set_state_async(WindowState::Minimized)?;
            } else if let Some(w) = windows.first() {
                let window = Window::from(w.id.handle);
                if window.is_window() {
                    window.unminimize()?;
                    window.focus()?;
                }
            }
        }
    }
    Ok(())
}

/// Mirrors the Dock executable matching in src/ui/svelte/weg/dockTray.ts.
fn get_windows_for_item<'a>(
    item: &WegItemData,
    interactables: &'a [UserAppWindow],
) -> Vec<&'a UserAppWindow> {
    let item_command = item
        .relaunch
        .as_ref()
        .map(|r| normalize_windows_path(&r.command));
    let item_path = normalize_windows_path(&item.path.to_string_lossy());
    let has_launch_args = item
        .relaunch
        .as_ref()
        .and_then(|r| r.args.as_ref())
        .is_some_and(|args| match args {
            RelaunchArguments::Array(args) => !args.is_empty(),
            RelaunchArguments::String(args) => !args.is_empty(),
        });
    let runtime_paths = if item.umid.as_deref().is_none_or(str::is_empty) && !has_launch_args {
        dock_runtime_paths(item_command.as_deref().unwrap_or(&item_path))
    } else {
        Vec::new()
    };

    interactables
        .iter()
        .filter(|w| {
            if let Some(umid) = w.umid.as_deref().filter(|umid| !umid.is_empty()) {
                return item.umid.as_deref() == Some(umid);
            }

            let Some(path) = &w.process.path else {
                return false;
            };
            let win_path = normalize_windows_path(&path.to_string_lossy());
            !win_path.is_empty()
                && (item_command.as_deref() == Some(&win_path)
                    || item_path == win_path
                    || runtime_paths.contains(&win_path))
        })
        .collect()
}

fn normalize_windows_path(path: &str) -> String {
    let normalized = path.replace('/', "\\").to_lowercase();
    if let Some(unc_path) = normalized.strip_prefix("\\\\?\\unc\\") {
        return format!("\\\\{unc_path}");
    }
    if let Some(path) = normalized.strip_prefix("\\\\?\\") {
        return path.to_owned();
    }
    normalized
}

fn dock_runtime_paths(executable: &str) -> Vec<String> {
    let relative_path = if matches!(executable.as_bytes(), [b'a'..=b'z', b':', b'\\', ..]) {
        &executable[3..]
    } else if let Some(unc_path) = executable.strip_prefix("\\\\") {
        let mut parts = unc_path.splitn(3, '\\');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(server), Some(share), Some(path)) if !server.is_empty() && !share.is_empty() => {
                path
            }
            _ => return Vec::new(),
        }
    } else {
        return Vec::new();
    };
    if !relative_path
        .strip_suffix(".exe")
        .is_some_and(|stem| !stem.is_empty())
    {
        return Vec::new();
    }
    let Some((root, file)) = executable.rsplit_once('\\') else {
        return Vec::new();
    };
    let mut paths = vec![format!("{root}\\app\\{file}")];
    if let Some(stem) = file
        .strip_suffix("launcher.exe")
        .filter(|stem| !stem.is_empty())
    {
        paths.push(format!("{root}\\main\\current_new\\{stem}.exe"));
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_paths_match_within_the_same_installation() {
        let feishu = normalize_windows_path(r"D:\Apps\Feishu\Feishu.exe");
        assert_eq!(
            dock_runtime_paths(&feishu),
            [r"d:\apps\feishu\app\feishu.exe"]
        );
        let dingtalk = normalize_windows_path(r"\\?\D:\Apps\DingTalk\DingtalkLauncher.exe");
        assert_eq!(
            dock_runtime_paths(&dingtalk),
            [
                r"d:\apps\dingtalk\app\dingtalklauncher.exe",
                r"d:\apps\dingtalk\main\current_new\dingtalk.exe"
            ]
        );
        assert!(dock_runtime_paths(r"dingtalklauncher.exe").is_empty());
    }
}
