//! Fork (specs/fork-rust-communication-prompt.md): the `communication` override of the desktop app-server's main sessions.

use std::sync::Arc;

use rust_cli_kernel_api::incognito::IncognitoKey;
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::prompt_overrides::PromptOverrides;

use crate::PromptAssembler;
use crate::config::CommunicationPrompt;
use crate::project_memory::is_main_request;

impl PromptAssembler {
    /// Fork: attach the port that answers the `communication` override per session.
    #[must_use]
    pub fn with_prompt_overrides(mut self, overrides: Arc<dyn PromptOverrides>) -> Self {
        self.prompt_overrides = Some(overrides);
        self
    }

    /// The override text for this request: only the Node option reads it, only a main request gets it (Node
    /// `resolveMainAgentSystemPromptOverrides` gives a child the code defaults), and an incognito session without
    /// `systemPromptOverrides` ignores the file without asking.
    pub(crate) async fn communication_override(&self, request: &ContextRequest) -> Option<String> {
        if self.config.communication != CommunicationPrompt::Node
            || !is_main_request(request)
            || self.excludes(request, IncognitoKey::SystemPromptOverrides)
        {
            return None;
        }
        self.prompt_overrides
            .as_ref()?
            .communication(&request.session)
            .await
    }
}
