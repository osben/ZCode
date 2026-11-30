//! Fork (specs/fork-rust-communication-prompt.md, specs/fork-rust-system-prompt-keys.md): the persisted prompt overrides of
//! the desktop app-server's main sessions.

use std::sync::Arc;

use rust_cli_kernel_api::incognito::IncognitoKey;
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::prompt_overrides::{PromptOverrides, SystemPromptOverrides};

use crate::PromptAssembler;
use crate::config::CommunicationPrompt;
use crate::project_memory::is_main_request;

impl PromptAssembler {
    /// Fork: attach the port that answers the system prompt overrides per session.
    #[must_use]
    pub fn with_prompt_overrides(mut self, overrides: Arc<dyn PromptOverrides>) -> Self {
        self.prompt_overrides = Some(overrides);
        self
    }

    /// The override texts for this request: only the Node option reads them, only a main request gets them (Node
    /// `resolveMainAgentSystemPromptOverrides` gives a child the code defaults), and an incognito session without
    /// `systemPromptOverrides` ignores the files without asking. Anything else gets no override at all.
    pub(crate) async fn prompt_key_overrides(
        &self,
        request: &ContextRequest,
    ) -> SystemPromptOverrides {
        if self.config.communication != CommunicationPrompt::Node
            || !is_main_request(request)
            || self.excludes(request, IncognitoKey::SystemPromptOverrides)
        {
            return SystemPromptOverrides::default();
        }
        match &self.prompt_overrides {
            Some(port) => port.overrides(&request.session).await,
            None => SystemPromptOverrides::default(),
        }
    }
}
