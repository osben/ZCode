//! Fork (specs/fork-rust-project-memory.md, slice 5): the texts and small pure rules of the manual `/dream`.
//!
//! Node: `core/src/memory/dream.ts` (`buildMemoryDreamPrompt`), `core/src/runtime/helpers/commands.ts` (`parseDreamCommand`),
//! `core/src/runtime/methods/dream.ts` (the replies) and `core/src/runtime/helpers/project-memory-dream.ts` (notification,
//! update, activity label, final summary). The replies and the fixed lines of the update are files under `prompts/system/`
//! that `scripts/rust-cli/project-memory-dream-goldens.ts` wrote from Node's code, so the dashes in them are Node's own.

use rust_cli_kernel_api::dream::{DreamOutcome, DreamSkip, MemoryUpdate};
use rust_cli_kernel_api::message::{ContentBlock, Message};
use rust_cli_prompts::texts::{self, render, render_words};
use serde_json::Value;

use crate::js::{is_js_space, slice_utf16, trim_js};

/// Node `parseDreamCommand`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DreamCommand {
    /// Exactly `/dream`.
    Run,
    /// `/dream` followed by whitespace and anything: a usage reply, never a prompt.
    Usage,
}

pub fn parse_dream_command(input: &str) -> Option<DreamCommand> {
    let trimmed = trim_js(input);
    if trimmed == "/dream" {
        return Some(DreamCommand::Run);
    }
    // `/^\/dream\s/`: a multiline composer can submit "/dream\n..." and it stays a usage error, while "/dreamer" falls through.
    let rest = trimmed.strip_prefix("/dream")?;
    rest.chars()
        .next()
        .is_some_and(is_js_space)
        .then_some(DreamCommand::Usage)
}

/// The registry description and first progress line of a run (Node `DREAM_BACKGROUND_TASK_DESCRIPTION`).
pub const TASK_DESCRIPTION: &str = "Consolidating project memory\u{2026}";

/// The longest title or label Node shows, in UTF-16 units.
const LABEL_UNITS: usize = 120;

/// Node `buildMemoryDreamPrompt`: the body (the override, or the default) with `{{memoryRoot}}` and `{{transcriptRoot}}`, then the
/// runtime's fixed tail that no override replaces.
pub fn build_dream_prompt(
    memory_root: &str,
    override_body: Option<&str>,
    session_ids: &[String],
    transcript_root: &str,
) -> String {
    let template = match override_body.map(trim_js) {
        Some(body) if !body.is_empty() => body,
        _ => texts::project_memory_dream(),
    };
    let body = render_words(
        template,
        &[
            ("memoryRoot", memory_root),
            ("transcriptRoot", transcript_root),
        ],
    );
    let lines = session_ids
        .iter()
        .map(|id| format!("- {id}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tail = render(
        texts::project_memory_dream_tail(),
        &[
            ("count", &session_ids.len().to_string()),
            ("sessions", &lines),
        ],
    );
    format!("{body}{tail}")
}

pub fn usage_reply() -> &'static str {
    texts::project_memory_dream_usage()
}

pub fn started_reply() -> &'static str {
    texts::project_memory_dream_started()
}

/// Node `formatDreamCommandResponse` for a skipped launch.
pub fn skip_reply(reason: DreamSkip) -> &'static str {
    match reason {
        DreamSkip::Disabled => texts::project_memory_dream_skip_disabled(),
        DreamSkip::Remote => texts::project_memory_dream_skip_remote(),
        DreamSkip::LockHeld => texts::project_memory_dream_skip_lock(),
        DreamSkip::NoFreshTranscripts => texts::project_memory_dream_skip_empty(),
    }
}

/// Node `dreamCompletedDescription`: the first line of the summary, at most 120 UTF-16 units, `Dream completed` when empty.
pub fn completed_description(summary: &str) -> String {
    let first = summary.split('\n').next().unwrap_or_default();
    if first.is_empty() {
        "Dream completed".to_owned()
    } else {
        slice_utf16(first, LABEL_UNITS).to_owned()
    }
}

/// Node `dreamNotificationTitle`.
pub fn notification_title(outcome: &DreamOutcome) -> String {
    match outcome {
        DreamOutcome::Consolidated { summary, .. } => {
            let title = format!("Dream: {}", completed_description(summary));
            slice_utf16(&title, LABEL_UNITS).to_owned()
        }
        DreamOutcome::Failed { .. } => "Dream failed".to_owned(),
    }
}

/// Node `dreamNotificationText`.
pub fn notification_text(outcome: &DreamOutcome) -> String {
    match outcome {
        DreamOutcome::Consolidated {
            summary,
            touched_paths,
        } => {
            let files = if touched_paths.is_empty() {
                String::new()
            } else {
                format!("\nFiles changed: {}", touched_paths.join(", "))
            };
            format!("Background memory consolidation (dream) finished.\n{summary}{files}")
        }
        DreamOutcome::Failed { message } => {
            let detail = if message.is_empty() {
                String::new()
            } else {
                format!(": {message}")
            };
            format!("Background memory consolidation (dream) failed{detail}.")
        }
    }
}

/// The progress label of the run's request `index` (zero based), `Model request N…`.
pub fn request_label(index: usize) -> String {
    format!("Model request {}\u{2026}", index + 1)
}

/// Node `describeDreamToolActivity`: the tool name and its first non-empty target, at most 120 UTF-16 units.
pub fn activity_label(tool: &str, input: &Value) -> String {
    let Some(fields) = input.as_object() else {
        return tool.to_owned();
    };
    let target = ["file_path", "command", "pattern", "path", "query"]
        .iter()
        .filter_map(|key| fields.get(*key).and_then(Value::as_str))
        .find(|value| !value.is_empty());
    match target {
        Some(target) => slice_utf16(&format!("{tool} {target}"), LABEL_UNITS).to_owned(),
        None => tool.to_owned(),
    }
}

/// Node `finalAssistantText`: the last non-empty assistant text of the entries the loop added, text blocks joined and trimmed.
pub fn final_assistant_text(entries: &[Message]) -> Option<String> {
    entries.iter().rev().find_map(|entry| {
        let Message::Assistant(message) = entry else {
            return None;
        };
        let text: String = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let trimmed = trim_js(&text);
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Node `memoryUpdateSummary`.
pub fn update_summary(files: usize) -> String {
    format!(
        "consolidated {files} memory file{}",
        if files == 1 { "" } else { "s" }
    )
}

/// Node `formatProjectMemoryUpdate`: the `memory_update` reminder body.
pub fn format_memory_update(update: &MemoryUpdate) -> String {
    let mut lines = vec![format!(
        "Background memory consolidation updated your memory directory: {}",
        update.summary
    )];
    if !update.paths.is_empty() {
        lines.push(format!("Files changed: {}", update.paths.join(", ")));
    }
    if !update.in_context_paths.is_empty() {
        lines.push(render(
            texts::project_memory_update_stale(),
            &[("paths", &update.in_context_paths.join(", "))],
        ));
    }
    lines.push(texts::project_memory_update_ambient().to_owned());
    lines.join("\n")
}

#[cfg(test)]
#[path = "dream_text_tests.rs"]
mod tests;
