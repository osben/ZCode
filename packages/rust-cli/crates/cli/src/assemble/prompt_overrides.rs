//! Fork (specs/fork-rust-communication-prompt.md, C5): the `communication` override port of the desktop app-server.
//!
//! Node reads `<home>/.zcode/system-prompt/communication.md` when a session's runtime is created and keeps the value for that
//! runtime. This port reads it on the first ask of a session and keeps the answer until the session closes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::prompt_overrides::PromptOverrides;
use rust_cli_memory::load_communication_override;

pub(crate) struct OverrideFiles {
    /// The user's home; None reads no file.
    home: Option<PathBuf>,
    frozen: Mutex<HashMap<SessionId, Option<String>>>,
}

impl OverrideFiles {
    pub(crate) fn new(home: Option<PathBuf>) -> Self {
        Self {
            home,
            frozen: Mutex::default(),
        }
    }

    fn kept(&self, session: &SessionId) -> Option<Option<String>> {
        self.frozen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()
    }
}

#[async_trait]
impl PromptOverrides for OverrideFiles {
    async fn communication(&self, session: &SessionId) -> Option<String> {
        if let Some(kept) = self.kept(session) {
            return kept;
        }
        let read = match &self.home {
            Some(home) => load_communication_override(home).await,
            None => None,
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
