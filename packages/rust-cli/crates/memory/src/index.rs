//! Node's MEMORY.md index formatter (specs/fork-rust-project-memory.md section 1.2, core `memory/index-content.ts`
//! `formatProjectMemoryIndexContent`): drop a leading YAML block, drop the top-level HTML comment tokens the Markdown lexer
//! finds, trim, then cap at 200 lines and 25,000 UTF-16 units, eliding the middle.
//!
//! Lengths and cuts are in UTF-16 units, as in JS. Known difference: a cut that lands inside a surrogate pair leaves a
//! lone surrogate in Node and U+FFFD here (it needs an index line with an emoji at exactly the cut).

use regress::Regex;
use rust_cli_kernel_api::persisted_output::format_bytes;

use crate::blocks::{Kind, lex};
use crate::js::{trim_js, trim_start_js};

const LINE_LIMIT: usize = 200;
const CHARACTER_LIMIT: usize = 25_000;
/// The kept budget is biased to the tail, where the newest entries are appended.
const HEAD_SHARE: f64 = 0.3;
/// The marker line and the two blank lines around it count against the line cap.
const RESERVED_LINES: usize = 3;
const NEWLINE: u16 = b'\n' as u16;

/// The index text as the model sees it, from the file's raw content. An empty result means there is no index to announce.
pub fn format_project_memory_index(content: &str) -> String {
    let without_front_matter = strip_front_matter(content);
    format_index_content(&strip_top_level_html_comments(&without_front_matter))
}

/// `content.replace(/^---\s*\n[\s\S]*?---\s*\n?/u, "")`: only the first match, anchored at the start.
fn strip_front_matter(content: &str) -> String {
    let Some(pattern) = Regex::with_flags(r"^---\s*\n[\s\S]*?---\s*\n?", "u").ok() else {
        return content.to_owned();
    };
    match pattern.find(content) {
        Some(found) => content[found.end()..].to_owned(),
        None => content.to_owned(),
    }
}

/// `stripTopLevelMarkdownHtmlComments`: only html tokens of the Markdown lexer lose their comments; text inside lists,
/// quotes, paragraphs and code stays.
fn strip_top_level_html_comments(content: &str) -> String {
    if !content.contains("<!--") {
        return content.to_owned();
    }
    let Some(tokens) = lex(content) else {
        return content.to_owned();
    };
    let mut result = String::with_capacity(content.len());
    for token in tokens {
        if token.kind == Kind::Html {
            let start = trim_start_js(&token.raw);
            if start.starts_with("<!--") && start.contains("-->") {
                let without = remove_comments(&token.raw);
                if !trim_js(&without).is_empty() {
                    result.push_str(&without);
                }
                continue;
            }
        }
        result.push_str(&token.raw);
    }
    result
}

/// `replace(/<!--[\s\S]*?-->/gu, "")`.
fn remove_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        let after_open = open + 4;
        let Some(close) = rest[after_open..].find("-->") else {
            break;
        };
        out.push_str(&rest[..open]);
        rest = &rest[after_open + close + 3..];
    }
    out.push_str(rest);
    out
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `formatMemoryIndexContent`.
fn format_index_content(content: &str) -> String {
    let trimmed = trim_js(content);
    if trimmed.is_empty() {
        return String::new();
    }
    let all = units(trimmed);
    let lines: Vec<&[u16]> = all.split(|unit| *unit == NEWLINE).collect();
    let line_count = lines.len();
    let character_count = all.len();
    let line_truncated = line_count > LINE_LIMIT;
    let character_truncated = character_count > CHARACTER_LIMIT;
    if !line_truncated && !character_truncated {
        return trimmed.to_owned();
    }
    let kept = elide_middle(&lines, character_truncated);
    let size = match (character_truncated, line_truncated) {
        (true, false) => format!(
            "{} (limit: {}) \u{2014} index entries are too long",
            format_bytes(character_count as u64),
            format_bytes(CHARACTER_LIMIT as u64)
        ),
        (false, true) => format!("{line_count} lines (limit: {LINE_LIMIT})"),
        _ => format!(
            "{line_count} lines and {}",
            format_bytes(character_count as u64)
        ),
    };
    format!(
        "{kept}\n\n> WARNING: MEMORY.md is {size}. Only part of it was loaded. Keep index entries to one line under ~200 chars; move detail into topic files."
    )
}

fn marker(character_truncated: bool) -> String {
    if character_truncated {
        format!(
            "\u{2026}[MEMORY.md is over the {} cap; its middle is omitted]\u{2026}",
            format_bytes(CHARACTER_LIMIT as u64)
        )
    } else {
        format!(
            "\u{2026}[MEMORY.md is over the {LINE_LIMIT}-line cap; its middle is omitted]\u{2026}"
        )
    }
}

fn elide_middle(lines: &[&[u16]], character_truncated: bool) -> String {
    let marker = marker(character_truncated);
    let marker_len = marker.encode_utf16().count();
    let max_kept_lines = LINE_LIMIT - RESERVED_LINES;
    // The same f64 products as JS, so the floor lands on the same integer.
    let head_line_limit = (max_kept_lines as f64 * HEAD_SHARE).floor() as usize;
    let tail_line_limit = max_kept_lines - head_line_limit;
    if !character_truncated {
        let head = join(&lines[..head_line_limit.min(lines.len())]);
        let tail = join(&lines[lines.len().saturating_sub(tail_line_limit)..]);
        return format!("{}\n\n{marker}\n\n{}", string(&head), string(&tail));
    }
    // The marker and its two "\n\n" joins come out of the budget.
    let budget = CHARACTER_LIMIT.saturating_sub(marker_len + 4);
    let head_budget = (budget as f64 * HEAD_SHARE).floor() as usize;
    let head = take_head(lines, head_budget, head_line_limit);
    let tail = take_tail(lines, budget.saturating_sub(head.len()), tail_line_limit);
    format!("{}\n\n{marker}\n\n{}", string(&head), string(&tail))
}

fn join(lines: &[&[u16]]) -> Vec<u16> {
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push(NEWLINE);
        }
        out.extend_from_slice(line);
    }
    out
}

fn take_head(lines: &[&[u16]], max_chars: usize, max_lines: usize) -> Vec<u16> {
    let mut kept: Vec<&[u16]> = Vec::new();
    let mut length = 0;
    for line in lines {
        if kept.len() >= max_lines {
            break;
        }
        let next = length + line.len() + usize::from(!kept.is_empty());
        if next > max_chars {
            // A first entry longer than the whole head budget keeps a bounded leading slice instead of nothing.
            if kept.is_empty() && max_chars > 0 {
                return line[..max_chars.min(line.len())].to_vec();
            }
            break;
        }
        kept.push(line);
        length = next;
    }
    join(&kept)
}

fn take_tail(lines: &[&[u16]], max_chars: usize, max_lines: usize) -> Vec<u16> {
    let mut kept: Vec<&[u16]> = Vec::new();
    let mut length = 0;
    for line in lines.iter().rev() {
        if kept.len() >= max_lines {
            break;
        }
        let next = length + line.len() + usize::from(!kept.is_empty());
        if next > max_chars {
            if kept.is_empty() && max_chars > 0 {
                return line[line.len().saturating_sub(max_chars)..].to_vec();
            }
            break;
        }
        kept.insert(0, line);
        length = next;
    }
    join(&kept)
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
