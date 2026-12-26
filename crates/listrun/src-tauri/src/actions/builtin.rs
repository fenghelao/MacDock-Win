//! Built-in actions for launching indexed applications.

use super::{Action, ActionResult};
use crate::error::{AppError, AppResult};
use std::io::Write;
use std::process::Command;

pub struct LaunchAction;

pub struct OpenContainingDirectoryAction;
pub struct CopyPathAction;
pub struct RevealInExplorerAction;

impl Action for LaunchAction {
    fn name(&self) -> &'static str {
        "launch"
    }

    fn execute(&self, target: &str) -> AppResult<ActionResult> {
        if target.trim().is_empty() {
            return Err(AppError::InvalidSetting(
                "launch target cannot be empty".into(),
            ));
        }
        #[cfg(windows)]
        let result = Command::new("explorer.exe").arg(target).spawn();
        #[cfg(not(windows))]
        let result = Command::new(target).spawn();
        result.map_err(AppError::from)?;
        Ok(ActionResult {
            action: self.name().into(),
            success: true,
            message: target.into(),
        })
    }
}

fn validate_target(target: &str) -> AppResult<&str> {
    if target.trim().is_empty() {
        Err(AppError::InvalidSetting(
            "action target cannot be empty".into(),
        ))
    } else {
        Ok(target)
    }
}

impl Action for OpenContainingDirectoryAction {
    fn name(&self) -> &'static str {
        "open_containing_directory"
    }

    fn execute(&self, target: &str) -> AppResult<ActionResult> {
        let target = validate_target(target)?;
        let path = std::path::Path::new(target);
        let parent = path.parent().unwrap_or(path);
        #[cfg(windows)]
        let result = Command::new("explorer.exe").arg(parent).spawn();
        #[cfg(not(windows))]
        let result = Command::new("xdg-open").arg(parent).spawn();
        result.map_err(AppError::from)?;
        Ok(ActionResult {
            action: self.name().into(),
            success: true,
            message: parent.to_string_lossy().into_owned(),
        })
    }
}

impl Action for CopyPathAction {
    fn name(&self) -> &'static str {
        "copy_path"
    }

    fn execute(&self, target: &str) -> AppResult<ActionResult> {
        let target = validate_target(target)?;
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut process = Command::new("clip")
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .stdin(std::process::Stdio::piped())
                .spawn()
                .map_err(AppError::from)?;
            // clip.exe detects UTF-16LE by its BOM; UTF-8 input is otherwise
            // decoded using the local code page and corrupts Chinese paths.
            let input: Vec<u8> = [0xff, 0xfe]
                .into_iter()
                .chain(target.encode_utf16().flat_map(u16::to_le_bytes))
                .collect();
            process
                .stdin
                .take()
                .ok_or_else(|| AppError::State("clipboard input unavailable".into()))?
                .write_all(&input)
                .map_err(AppError::from)?;
            if !process.wait().map_err(AppError::from)?.success() {
                return Err(AppError::State("clipboard command failed".into()));
            }
        }
        #[cfg(not(windows))]
        {
            let mut process = Command::new("xclip")
                .args(["-selection", "clipboard"])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .map_err(AppError::from)?;
            process
                .stdin
                .take()
                .ok_or_else(|| AppError::State("clipboard input unavailable".into()))?
                .write_all(target.as_bytes())
                .map_err(AppError::from)?;
        }
        Ok(ActionResult {
            action: self.name().into(),
            success: true,
            message: target.into(),
        })
    }
}

impl Action for RevealInExplorerAction {
    fn name(&self) -> &'static str {
        "reveal_in_explorer"
    }

    fn execute(&self, target: &str) -> AppResult<ActionResult> {
        let target = validate_target(target)?;
        #[cfg(windows)]
        let result = Command::new("explorer.exe")
            .arg(format!("/select,{target}"))
            .spawn();
        #[cfg(not(windows))]
        let result = Command::new("xdg-open")
            .arg(
                std::path::Path::new(target)
                    .parent()
                    .unwrap_or(std::path::Path::new(target)),
            )
            .spawn();
        result.map_err(AppError::from)?;
        Ok(ActionResult {
            action: self.name().into(),
            success: true,
            message: target.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_rejects_empty_target() {
        let error = LaunchAction.execute("").unwrap_err();
        assert_eq!(error.kind(), "invalid_setting");
    }
}
