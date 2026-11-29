//! Fork (specs/fork-rust-project-memory.md, slice 5): the sessions whose transcripts feed a dream (Node
//! `selectProjectDreamSessions`, `core/src/runtime/helpers/project-memory-dream.ts`).

use rust_cli_kernel_api::dream::DreamSource;
use rust_cli_kernel_api::ids::SessionId;

/// The sessions of the shared index a dream of `current` may read: every one except `current`, a main-equivalent one (a NULL task
/// type counts), not an incognito session without `memory`, in this workspace. The workspace is matched by identity when the
/// session has one (a blank identity is none), otherwise by the resolved directory.
pub fn select_dream_sessions(
    current: &SessionId,
    workspace_path: &str,
    workspace_identity: Option<&str>,
    rows: &[DreamSource],
) -> Vec<SessionId> {
    let _ = (current, workspace_path, workspace_identity, rows);
    Vec::new()
}

#[cfg(test)]
#[path = "dream_sessions_tests.rs"]
mod tests;
