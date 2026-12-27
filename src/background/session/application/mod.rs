use std::sync::LazyLock;

use seelen_core::system_state::SeelenSession;

use crate::{error::Result, event_manager, utils::lock_free::TracedMutex};

// ─── Events ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum SessionManagerEvent {
    #[expect(dead_code)]
    Changed(Option<SeelenSession>),
}

event_manager!(SessionManager, SessionManagerEvent);

// ─── Manager ──────────────────────────────────────────────────────────────────

pub struct SessionManager {
    pub session: Option<SeelenSession>,
}

impl SessionManager {
    pub fn instance() -> &'static TracedMutex<SessionManager> {
        static INSTANCE: LazyLock<TracedMutex<SessionManager>> =
            LazyLock::new(|| TracedMutex::new(SessionManager::load()));
        &INSTANCE
    }

    /// Upstream Seelen Cloud accounts are disabled in MacDock-Win.
    fn load() -> Self {
        SessionManager { session: None }
    }

    /// Locally installed resources are never gated behind an upstream cloud paywall.
    pub fn has_premium_access(&self) -> bool {
        true
    }

    pub fn login() -> Result<()> {
        Err("Cloud account sign-in is disabled in MacDock-Win".into())
    }

    pub async fn logout() -> Result<()> {
        Ok(())
    }
}
