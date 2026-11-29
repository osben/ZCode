//! Fork (slice 4): Node's extraction eligibility and message count (`core/src/memory/extraction.ts`
//! `evaluateMemoryExtraction`).
//!
//! Node judges a snapshot when it starts to run, against the cursor of that moment: a segment that holds a Write or Edit of a file
//! inside the memory root, or no user prose of at least three words, is skipped and the cursor moves past it.

use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::hooks::queued_command;
use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::{ContentBlock, Message, SystemMessage, UserOrigin};

use crate::js::is_js_space;

/// The words a human message must hold in one text block.
const MINIMUM_USER_WORDS: usize = 3;

/// Where relative file paths of the segment resolve and which directory counts as the memory root.
#[derive(Clone, Copy, Debug)]
pub struct PathScope<'a> {
    pub root: &'a str,
    pub working_directory: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    DirectMemoryWrite,
    NoUserProse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Run the model; `message_count` is the `~N messages` of the prompt.
    Run { message_count: usize },
    Skip {
        message_count: usize,
        reason: SkipReason,
    },
}

/// Node `evaluateMemoryExtraction`.
pub fn evaluate(
    messages: &[Message],
    cursor: Option<&MessageId>,
    scope: &PathScope<'_>,
) -> Decision {
    let message_count = count_after(messages, cursor);
    if contains_direct_write(messages, cursor, scope) {
        return Decision::Skip {
            message_count,
            reason: SkipReason::DirectMemoryWrite,
        };
    }
    if !contains_user_prose(messages, cursor) {
        return Decision::Skip {
            message_count,
            reason: SkipReason::NoUserProse,
        };
    }
    Decision::Run { message_count }
}

/// The messages after the cursor; a cursor that is not in the list leaves all of them (Node `findIndex` gives -1).
fn after<'a>(messages: &'a [Message], cursor: Option<&MessageId>) -> &'a [Message] {
    let Some(cursor) = cursor else {
        return messages;
    };
    match messages.iter().position(|message| message.id() == cursor) {
        Some(index) => &messages[index + 1..],
        None => messages,
    }
}

/// Conversation messages only: an assistant message (its tool results travel as user messages of the kernel and are not
/// counted, as Node keeps them inside the assistant message), a human message, a background task notification (Node's
/// model-only turn trigger, which is not a hidden reminder) and an interrupt marker. Announcements, hook context and kernel
/// notes are hidden records, which Node does not count.
fn count_after(messages: &[Message], cursor: Option<&MessageId>) -> usize {
    after(messages, cursor)
        .iter()
        .filter(|message| match message {
            Message::Assistant(_) => true,
            Message::User(user) => match &user.origin {
                UserOrigin::Human => true,
                UserOrigin::Meta { source } => source == queued_command::TASK_NOTIFICATION,
                UserOrigin::ToolResult { .. } | UserOrigin::CompactSummary => false,
            },
            Message::System(SystemMessage::Interrupted { .. }) => true,
            Message::Attachment(_) | Message::System(_) => false,
        })
        .count()
}

/// A Write or Edit of a path inside the root, whatever its outcome and extension. A cursor that is not found scans nothing
/// (Node does not look back over a conversation it cannot place the cursor in).
fn contains_direct_write(
    messages: &[Message],
    cursor: Option<&MessageId>,
    scope: &PathScope<'_>,
) -> bool {
    let segment = match cursor {
        None => messages,
        Some(cursor) => match messages.iter().position(|message| message.id() == cursor) {
            Some(index) => &messages[index + 1..],
            None => return false,
        },
    };
    let style = if cfg!(windows) {
        PathStyle::Windows
    } else {
        PathStyle::Posix
    };
    segment.iter().any(|message| {
        let Message::Assistant(assistant) = message else {
            return false;
        };
        assistant.content.iter().any(|block| {
            let ContentBlock::ToolUse { name, input, .. } = block else {
                return false;
            };
            if name != "Write" && name != "Edit" {
                return false;
            }
            let Some(path) = input.get("file_path").and_then(|path| path.as_str()) else {
                return false;
            };
            if path.is_empty() {
                return false;
            }
            let resolved = if style.is_absolute(path) {
                style.normalize(path)
            } else {
                style.normalize(&style.join(scope.working_directory, &[path]))
            };
            rust_cli_policy::memory_file::contained_relative(style, scope.root, &resolved).is_some()
        })
    })
}

/// One human text block of at least three words (JS `\s` splitting); blocks are judged one by one.
fn contains_user_prose(messages: &[Message], cursor: Option<&MessageId>) -> bool {
    after(messages, cursor).iter().any(|message| {
        let Message::User(user) = message else {
            return false;
        };
        matches!(user.origin, UserOrigin::Human)
            && user.content.iter().any(|block| match block {
                ContentBlock::Text { text } => {
                    text.split(is_js_space)
                        .filter(|word| !word.is_empty())
                        .count()
                        >= MINIMUM_USER_WORDS
                }
                _ => false,
            })
    })
}

#[cfg(test)]
#[path = "extraction_gate_tests.rs"]
mod tests;
