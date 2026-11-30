//! Fork: nested AGENTS.md on the desktop app-server, delivered as Node does it (specs/fork-rust-nested-agents-md.md).
//!
//! Node appends one `<system-reminder>` block to the model content of the tool result that touched the folder. The
//! query executor asks [`crate::orchestration::ContextBuilder::tool_result_reminder`] for it when a call's result
//! arrives; this module holds what both sides share: the call, the in-flight reservation of one model response, the tool
//! result budgets, and the text helpers that add the block to a result and take it out again.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::env::WorkspaceRef;
use crate::ids::SessionId;
use crate::message::ToolResultContent;

/// Node `NESTED_INSTRUCTION_MAX_CONTEXT_BYTES`: the injected nested bytes that may be visible in one history.
pub const MAX_CONTEXT_BYTES: usize = 64 * 1024;

/// The block's opening, as the result text carries it after the separator.
const BLOCK_HEAD: &str = "<system-reminder>\n[nested-agents-md path=\"";
const BLOCK_TAIL: &str = "\n</system-reminder>";
/// Node `FORMATTED_CONTEXT_SEPARATOR`.
const SEPARATOR: &str = "\n\n";

/// A call whose result has arrived: what discovery needs to find the folders it touched.
pub struct NestedCall<'a> {
    pub session: &'a SessionId,
    pub workspace: &'a WorkspaceRef,
    pub tool: &'a str,
    pub input: &'a Value,
    /// The text of the result the model will see, before the reminder (Node `serialization.content`).
    pub text: &'a str,
}

/// How a reservation attempt ended (Node `NestedReservationOutcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserved {
    Reserved,
    Duplicate,
    OverBudget,
}

/// The files the calls of one model response delivered, which the history does not show yet (Node
/// `NestedInstructionTracker` reservations). A streamed call finishes before its assistant message is committed, so a
/// second call of the same response would otherwise see neither the first one's reminder nor a marker. The batch that
/// owns it is the settlement point: it is dropped with the response.
#[derive(Debug, Default)]
pub struct NestedReservation {
    reserved: HashMap<String, usize>,
}

impl NestedReservation {
    /// Whether this response delivered the file already.
    pub fn holds(&self, key: &str) -> bool {
        self.reserved.contains_key(key)
    }

    /// The bytes reserved for files the history does not show. A file the history already has adds none: once its result
    /// is committed, the marker counts it, and it must not count twice.
    pub fn pending_bytes(&self, delivered: &HashSet<String>) -> usize {
        self.reserved
            .iter()
            .filter(|(key, _)| !delivered.contains(*key))
            .map(|(_, bytes)| *bytes)
            .sum()
    }

    /// Check and add in one step (Node `reserve`). `available` is the context budget left after the bytes visible in
    /// the history.
    pub fn reserve(
        &mut self,
        key: &str,
        bytes: usize,
        available: usize,
        delivered: &HashSet<String>,
    ) -> Reserved {
        if self.reserved.contains_key(key) {
            return Reserved::Duplicate;
        }
        if bytes + self.pending_bytes(delivered) > available {
            return Reserved::OverBudget;
        }
        self.reserved.insert(key.to_owned(), bytes);
        Reserved::Reserved
    }
}

/// Node's `min(maxModelBytes, maxInlineBytes)` of a tool's `resultBudget` (`resolveMaxModelBytes`), for the tools that
/// trigger discovery; any other tool has Node's `DEFAULT_RESULT_BUDGET`. The numbers are the handlers' own
/// (`read.ts`: `READ_MAX_FILE_SIZE_BYTES`; `edit.ts`, `write.ts`, `glob.ts`: 100000; `grep.ts`: 20000; `bash.ts`: 30000),
/// checked by the nested goldens.
pub fn result_budget_bytes(tool: &str) -> usize {
    match tool {
        crate::tool_names::READ => 256 * 1024,
        crate::tool_names::GREP => 20_000,
        crate::tool_names::BASH => 30_000,
        _ => 100_000,
    }
}

/// The text of a result as Node's `modelMessageContentToText` joins it: the non-empty text blocks, separated by a blank
/// line. None for a result with another kind of block: it gets no reminder.
pub fn result_text(content: &[ToolResultContent]) -> Option<String> {
    let mut parts = Vec::new();
    for block in content {
        match block {
            ToolResultContent::Text { text } => {
                if !text.is_empty() {
                    parts.push(text.as_str());
                }
            }
            ToolResultContent::Image { .. }
            | ToolResultContent::Document { .. }
            | ToolResultContent::ToolReference { .. } => return None,
        }
    }
    Some(parts.join("\n\n"))
}

/// Adds the reminder to a text-only result: after the one text block with Node's separator, or as a block of its own
/// after several (Node appends a block to a content array).
pub fn append(content: &mut Vec<ToolResultContent>, reminder: &str) {
    match content.as_mut_slice() {
        [ToolResultContent::Text { text }] => {
            text.push_str(SEPARATOR);
            text.push_str(reminder);
        }
        _ => content.push(ToolResultContent::Text {
            text: reminder.to_owned(),
        }),
    }
}

/// The text without the nested reminder [`append`] added: the separator and the block at its end. A block that the output
/// itself begins with, with no separator before it, is the output's and stays.
pub fn strip(text: &str) -> &str {
    if !text.ends_with(BLOCK_TAIL) {
        return text;
    }
    let Some(at) = text.rfind(BLOCK_HEAD) else {
        return text;
    };
    text[..at].strip_suffix(SEPARATOR).unwrap_or(text)
}

/// [`strip`] for the blocks of a result: the last text block with the reminder cut, or dropped when it was only the
/// reminder (the shape [`append`] gives a result of several blocks).
pub fn strip_content(content: &[ToolResultContent]) -> Vec<ToolResultContent> {
    let mut out = content.to_vec();
    let several = out.len() > 1;
    let Some(ToolResultContent::Text { text }) = out.last_mut() else {
        return out;
    };
    // The block of its own that [`append`] gives a result of several blocks.
    if several && text.starts_with(BLOCK_HEAD) && text.ends_with(BLOCK_TAIL) {
        out.pop();
        return out;
    }
    let cut = strip(text).len();
    text.truncate(cut);
    out
}

#[cfg(test)]
#[path = "nested_instructions_tests.rs"]
mod tests;
