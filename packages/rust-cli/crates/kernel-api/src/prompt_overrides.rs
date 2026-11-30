//! Fork (desktop App): the persisted system prompt overrides of the main sessions (specs/fork-rust-communication-prompt.md).
//!
//! Node reads `~/.zcode/system-prompt/<key>.md` once when a session's runtime is created and never again for that runtime
//! (`bootstrap/src/system-prompt.ts`). [`PromptOverrides`] is the one owner of that frozen value per session. Only the
//! desktop app-server installs one; the memory keys keep their own port ([`crate::project_memory`]).

use async_trait::async_trait;

use crate::ids::SessionId;

#[async_trait]
pub trait PromptOverrides: Send + Sync {
    /// The `communication` override of `session`: the trimmed text of a usable file, None for a missing, empty or blank file.
    /// The first answer for a session is kept until [`forget`](Self::forget).
    async fn communication(&self, session: &SessionId) -> Option<String>;

    /// The session closed: drop what was kept for it.
    fn forget(&self, _session: &SessionId) {}
}
