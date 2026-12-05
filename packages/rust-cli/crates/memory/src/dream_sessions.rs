//! Fork (specs/fork-rust-project-memory.md, slice 5): the sessions whose transcripts feed a dream (Node
//! `selectProjectDreamSessions`, `core/src/runtime/helpers/project-memory-dream.ts`).

use rust_cli_kernel_api::dream::DreamSource;
use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::incognito::IncognitoKey;

use crate::js::trim_js;

/// Node `isMainMemoryTaskType`: a NULL task type counts.
fn is_main_task_type(task_type: Option<&str>) -> bool {
    matches!(
        task_type,
        None | Some("interactive" | "fork" | "selection_side_chat" | "workflow_parent")
    )
}

fn style() -> PathStyle {
    if cfg!(windows) {
        PathStyle::Windows
    } else {
        PathStyle::Posix
    }
}

/// Node `resolve(path)` for the absolute paths a session row holds: normalized, no trailing separator.
fn resolved(path: &str) -> String {
    style().normalize(path)
}

/// The sessions of the shared index a dream of `current` may read: every one except `current`, a main-equivalent one (a NULL task
/// type counts), not an incognito session without `memory`, in this workspace. The workspace is matched by identity when the
/// session has one (a blank identity is none), otherwise by the resolved directory.
pub fn select_dream_sessions(
    current: &SessionId,
    workspace_path: &str,
    workspace_identity: Option<&str>,
    rows: &[DreamSource],
) -> Vec<SessionId> {
    let identity = workspace_identity
        .map(trim_js)
        .filter(|identity| !identity.is_empty());
    let path = identity.is_none().then(|| resolved(workspace_path));
    rows.iter()
        .filter(|row| row.id != *current)
        .filter(|row| is_main_task_type(row.task_type.as_deref()))
        // An incognito session without memory must never feed another session's dream.
        .filter(|row| {
            row.incognito
                .is_none_or(|profile| profile.includes(IncognitoKey::Memory))
        })
        .filter(|row| match (&identity, &path) {
            (Some(identity), _) => row.workspace_id.as_deref() == Some(*identity),
            (None, Some(path)) => resolved(&row.directory) == *path,
            (None, None) => false,
        })
        .map(|row| row.id.clone())
        .collect()
}

#[cfg(test)]
#[path = "dream_sessions_tests.rs"]
mod tests;
