//! Fork: what the model can see of the nested AGENTS.md files (core `context/nested-instructions/history.ts`).
//!
//! The delivered set is derived from the provider-visible history, not kept: a compaction or a resume changes the
//! history, so the answer follows what the model still has. A file counts as delivered when a visible tool result carries
//! its reminder marker, or when a visible full `Read` of it still has its numbered body.

use std::collections::{HashMap, HashSet};

use rust_cli_kernel_api::message::{ContentBlock, Message, ToolResultContent};
use rust_cli_kernel_api::tool_names::READ;
use serde_json::Value;

use crate::nested_node_paths::Paths;

/// Node `FILE_UNCHANGED_STUB`: a Read whose cached view is fresh carries no file body, so it proves nothing.
const FILE_UNCHANGED_STUB: &str = "Wasted call \u{2014} file unchanged since your last Read. Refer to that earlier tool_result instead.";
const MARKER_PREFIX: &str = "[nested-agents-md ";
const REMINDER_OPEN: &str = "<system-reminder>\n";

/// The nested files visible to the model.
#[derive(Default)]
pub(crate) struct History {
    /// Comparison keys of the files already visible.
    pub delivered: HashSet<String>,
    /// The injected bytes of the reminders still visible.
    pub bytes: usize,
}

/// The marker line of a file: its path is a JSON string, so a quote or a backslash in a folder name cannot end it early.
pub(crate) fn marker(path: &str, bytes: usize) -> String {
    let encoded = serde_json::to_string(path).unwrap_or_default();
    format!("{MARKER_PREFIX}path={encoded} bytes={bytes}]")
}

/// Node `readNestedInstructionHistory`. `window` is the history the model sees (`kernel_api::history::active`: since the
/// last compaction boundary, with the boundary's preserved segment put back), `cwd` the live cwd
/// a relative `file_path` of an earlier Read resolves against.
pub(crate) fn probe<'a>(
    window: impl IntoIterator<Item = &'a Message>,
    paths: Paths,
    cwd: &str,
) -> History {
    let mut history = History::default();
    // Full Read calls whose results have not been seen yet, by tool use id.
    let mut pending: HashMap<&str, String> = HashMap::new();
    for message in window {
        match message {
            Message::Assistant(assistant) => {
                for block in &assistant.content {
                    if let ContentBlock::ToolUse { id, name, input } = block
                        && name == READ
                        && let Some(key) = full_read_key(input, paths, cwd)
                    {
                        pending.insert(id.as_str(), key);
                    }
                }
            }
            Message::User(user) => {
                for block in &user.content {
                    let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = block
                    else {
                        continue;
                    };
                    if *is_error {
                        pending.remove(tool_use_id.as_str());
                        continue;
                    }
                    let text = text_of(content);
                    if let Some(key) = pending.remove(tool_use_id.as_str())
                        && text != FILE_UNCHANGED_STUB
                        && numbered(&text)
                    {
                        history.delivered.insert(key);
                    }
                    // Only the reminder's own marker lines count: the text after them is repository content.
                    for (path, bytes) in markers(&text) {
                        history.delivered.insert(paths.key(&path));
                        history.bytes = history.bytes.saturating_add(bytes);
                    }
                }
            }
            Message::Attachment(_) | Message::System(_) => {}
        }
    }
    history
}

/// Node `modelMessageContentToText`: the non-empty text blocks joined by a blank line.
fn text_of(content: &[ToolResultContent]) -> String {
    content
        .iter()
        .filter_map(ToolResultContent::text)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A Read result that still has its body: a numbered first line, as Node's `READ_BODY_FIRST_LINE`.
fn numbered(text: &str) -> bool {
    text.starts_with("1\t") || text.contains("\n1\t")
}

/// The key of a Read of the whole file (no `offset`, no `limit`); None for a ranged read.
fn full_read_key(input: &Value, paths: Paths, cwd: &str) -> Option<String> {
    let set = |name: &str| input.get(name).is_some_and(|value| !value.is_null());
    if set("offset") || set("limit") {
        return None;
    }
    let path = input.get("file_path").and_then(Value::as_str)?;
    if path.is_empty() {
        return None;
    }
    Some(paths.key(&paths.resolve(path, cwd)))
}

/// Node `readReminderMarkers`: the marker lines at the head of each reminder block. The scan stops at the first line that
/// is not a marker, so the file text that follows is never read as one.
fn markers(text: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if !text.contains(MARKER_PREFIX) {
        return out;
    }
    let mut from = 0;
    while from < text.len() {
        let Some(open) = text[from..].find(REMINDER_OPEN).map(|at| from + at) else {
            break;
        };
        let mut cursor = open + REMINDER_OPEN.len();
        while cursor < text.len() {
            let line_end = text[cursor..]
                .find('\n')
                .map_or(text.len(), |at| cursor + at);
            let Some((path, bytes)) = marker_line(&text[cursor..line_end]) else {
                break;
            };
            if let Some(path) = path {
                out.push((path, bytes));
            }
            cursor = line_end + 1;
        }
        from = cursor;
    }
    out
}

/// One marker line: `[nested-agents-md path=<JSON string> bytes=<digits>]` and nothing else. The outer Option is whether
/// the line is a marker; the inner one is whether its path parsed (Node skips a marker whose path is not a string).
fn marker_line(line: &str) -> Option<(Option<String>, usize)> {
    let rest = line.strip_prefix("[nested-agents-md path=")?;
    let literal_end = json_string_end(rest)?;
    let (literal, tail) = rest.split_at(literal_end);
    let digits = tail.strip_prefix(" bytes=")?.strip_suffix(']')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let bytes = digits.parse::<usize>().unwrap_or(usize::MAX);
    let path = serde_json::from_str::<String>(literal).ok();
    Some((path, bytes))
}

/// The end of a leading `"(?:[^"\\\n]|\\.)*"`: the index after the closing quote.
fn json_string_end(text: &str) -> Option<usize> {
    let mut chars = text.char_indices();
    if chars.next()?.1 != '"' {
        return None;
    }
    while let Some((at, character)) = chars.next() {
        match character {
            '"' => return Some(at + 1),
            '\\' => {
                // `\\.`: any character but a JavaScript line terminator.
                let (_, next) = chars.next()?;
                if matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    return None;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}
