//! Fork (desktop App): the persisted system prompt overrides of the main sessions (specs/fork-rust-communication-prompt.md,
//! specs/fork-rust-system-prompt-keys.md).
//!
//! Node reads `~/.zcode/system-prompt/<key>.md` once when a session's runtime is created and never again for that runtime
//! (`bootstrap/src/system-prompt.ts`). [`PromptOverrides`] is the one owner of that frozen value per session. Only the
//! desktop app-server installs one; the memory keys keep their own port ([`crate::project_memory`]).

use async_trait::async_trait;

use crate::ids::SessionId;

/// The usable override text of each key the desktop's system prompt reads. A key without a usable file (missing, empty or
/// blank) is None and keeps the built-in text. Texts are already trimmed like JavaScript `trim()`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemPromptOverrides {
    /// `cli-prefix`: the first system block.
    pub cli_prefix: Option<String>,
    /// `identity-intro`: the intro sentence of the identity section.
    pub identity_intro: Option<String>,
    /// `harness`: the `# Harness` block.
    pub harness: Option<String>,
    /// `communication`: the whole Communication section.
    pub communication: Option<String>,
    /// `context-management`: the whole `# Context management` body.
    pub context_management: Option<String>,
}

#[async_trait]
pub trait PromptOverrides: Send + Sync {
    /// The overrides of `session`. The first answer for a session is kept until [`forget`](Self::forget).
    async fn overrides(&self, session: &SessionId) -> SystemPromptOverrides;

    /// The session closed: drop what was kept for it.
    fn forget(&self, _session: &SessionId) {}
}
