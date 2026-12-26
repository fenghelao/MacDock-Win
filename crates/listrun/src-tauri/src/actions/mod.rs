//! Explicit action boundary for safe, structured operations.

use crate::error::AppResult;

pub mod builtin;
pub mod custom;
use builtin::{
    CopyPathAction, LaunchAction, OpenContainingDirectoryAction, RevealInExplorerAction,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ActionResult {
    pub action: String,
    pub success: bool,
    pub message: String,
}

pub trait Action: Send + Sync {
    fn name(&self) -> &'static str;
    fn execute(&self, target: &str) -> AppResult<ActionResult>;
}

pub struct ActionDispatcher {
    actions: Vec<Box<dyn Action>>,
}

impl Default for ActionDispatcher {
    fn default() -> Self {
        Self {
            actions: vec![
                Box::new(LaunchAction),
                Box::new(OpenContainingDirectoryAction),
                Box::new(CopyPathAction),
                Box::new(RevealInExplorerAction),
            ],
        }
    }
}

impl ActionDispatcher {
    pub fn register<A: Action + 'static>(&mut self, action: A) {
        self.actions.push(Box::new(action));
    }

    pub fn execute(&self, name: &str, target: &str) -> AppResult<ActionResult> {
        self.actions
            .iter()
            .find(|action| action.name() == name)
            .ok_or_else(|| {
                crate::error::AppError::InvalidSetting(format!("unknown action: {name}"))
            })?
            .execute(target)
    }
}
