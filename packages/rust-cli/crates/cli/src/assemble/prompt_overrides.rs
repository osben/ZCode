//! Fork (specs/fork-rust-communication-prompt.md C5, specs/fork-rust-system-prompt-keys.md K3): the system prompt override
//! port of the desktop app-server.
//!
//! Node reads `<home>/.zcode/system-prompt/<key>.md` when a session's runtime is created and keeps the values for that
//! runtime. This port reads all five keys together on the first ask of a session and keeps the answer until the session
//! closes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::prompt_overrides::{PromptOverrides, SystemPromptOverrides};
use rust_cli_memory::load_system_prompt_overrides;

pub(crate) struct OverrideFiles {
    /// The user's home; None reads no file.
    home: Option<PathBuf>,
    frozen: Mutex<HashMap<SessionId, SystemPromptOverrides>>,
}

impl OverrideFiles {
    pub(crate) fn new(home: Option<PathBuf>) -> Self {
        Self {
            home,
            frozen: Mutex::default(),
        }
    }

    fn kept(&self, session: &SessionId) -> Option<SystemPromptOverrides> {
        self.frozen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()
    }
}

#[async_trait]
impl PromptOverrides for OverrideFiles {
    async fn overrides(&self, session: &SessionId) -> SystemPromptOverrides {
        if let Some(kept) = self.kept(session) {
            return kept;
        }
        let read = match &self.home {
            Some(home) => load_system_prompt_overrides(home).await,
            None => SystemPromptOverrides::default(),
        };
        // Two first asks of one session may both read; the first answer stored wins, so the session sees one value.
        self.frozen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(session.clone())
            .or_insert(read)
            .clone()
    }

    fn forget(&self, session: &SessionId) {
        self.frozen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }
}

#[cfg(test)]
#[path = "prompt_overrides_tests.rs"]
mod tests;
