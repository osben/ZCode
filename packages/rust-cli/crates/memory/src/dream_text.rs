//! Fork (specs/fork-rust-project-memory.md, slice 5): the texts and small pure rules of the manual `/dream`.
//!
//! Node: `core/src/memory/dream.ts` (`buildMemoryDreamPrompt`), `core/src/runtime/helpers/commands.ts` (`parseDreamCommand`),
//! `core/src/runtime/methods/dream.ts` (the replies) and `core/src/runtime/helpers/project-memory-dream.ts` (notification,
//! update, activity label, final summary). The replies and the fixed lines of the update are files under `prompts/system/`
//! that `scripts/rust-cli/project-memory-dream-goldens.ts` wrote from Node's code, so the dashes in them are Node's own.

use rust_cli_kernel_api::dream::{DreamOutcome, DreamSkip, MemoryUpdate};
use rust_cli_kernel_api::message::Message;
use serde_json::Value;

/// Node `parseDreamCommand`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DreamCommand {
    /// Exactly `/dream`.
    Run,
    /// `/dream` followed by whitespace and anything: a usage reply, never a prompt.
    Usage,
}

pub fn parse_dream_command(input: &str) -> Option<DreamCommand> {
    let _ = input;
    None
}

/// The registry description and first progress line of a run (Node `DREAM_BACKGROUND_TASK_DESCRIPTION`).
pub const TASK_DESCRIPTION: &str = "";

/// Node `buildMemoryDreamPrompt`: the body (the override, or the default) with `{{memoryRoot}}` and `{{transcriptRoot}}`, then the
/// runtime's fixed tail that no override replaces.
pub fn build_dream_prompt(
    memory_root: &str,
    override_body: Option<&str>,
    session_ids: &[String],
    transcript_root: &str,
) -> String {
    let _ = (memory_root, override_body, session_ids, transcript_root);
    String::new()
}

pub fn usage_reply() -> &'static str {
    ""
}

pub fn started_reply() -> &'static str {
    ""
}

/// Node `formatDreamCommandResponse` for a skipped launch.
pub fn skip_reply(reason: DreamSkip) -> &'static str {
    let _ = reason;
    ""
}

/// Node `dreamCompletedDescription`: the first line of the summary, at most 120 UTF-16 units, `Dream completed` when empty.
pub fn completed_description(summary: &str) -> String {
    let _ = summary;
    String::new()
}

/// Node `dreamNotificationTitle`.
pub fn notification_title(outcome: &DreamOutcome) -> String {
    let _ = outcome;
    String::new()
}

/// Node `dreamNotificationText`.
pub fn notification_text(outcome: &DreamOutcome) -> String {
    let _ = outcome;
    String::new()
}

/// The progress label of the run's request `index` (zero based), `Model request N…`.
pub fn request_label(index: usize) -> String {
    let _ = index;
    String::new()
}

/// Node `describeDreamToolActivity`: the tool name and its first non-empty target, at most 120 UTF-16 units.
pub fn activity_label(tool: &str, input: &Value) -> String {
    let _ = (tool, input);
    String::new()
}

/// Node `finalAssistantText`: the last non-empty assistant text of the entries the loop added, text blocks joined and trimmed.
pub fn final_assistant_text(entries: &[Message]) -> Option<String> {
    let _ = entries;
    None
}

/// Node `memoryUpdateSummary`.
pub fn update_summary(files: usize) -> String {
    let _ = files;
    String::new()
}

/// Node `formatProjectMemoryUpdate`: the `memory_update` reminder body.
pub fn format_memory_update(update: &MemoryUpdate) -> String {
    let _ = update;
    String::new()
}

#[cfg(test)]
#[path = "dream_text_tests.rs"]
mod tests;
