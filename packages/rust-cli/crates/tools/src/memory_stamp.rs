//! Fork (desktop App): the `originSessionId` stamp of a memory file (specs/fork-rust-project-memory.md, section 1.2 and 6.3).
//!
//! Node `stampMemoryOriginSessionId` (`core/src/memory/origin-session.ts`): a Write or Edit of a lower-case `.md` file under
//! the session's memory root gets `metadata.node_type: memory` (first) and `metadata.originSessionId` (the creating session)
//! in its front matter, once, when the origin is missing or empty. Node parses the front matter with the `yaml` package and
//! writes it back with `Document.toString()`, so the whole block is re-serialized. [`stamp`] reproduces that for the shapes
//! a model writes ([`crate::memory_stamp_yaml`]); a shape it does not know is written untouched.

use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_policy::memory_file::contained_relative;

use crate::memory_stamp_yaml::{self as yaml, Node, Parsed, Scalar};

const FENCE: &str = "---";

/// `content` with the stamp, or as it is. `file_path` is the resolved absolute path being written.
pub(crate) fn stamp(
    content: &str,
    file_path: &str,
    root: Option<&str>,
    session: &str,
    style: PathStyle,
) -> String {
    let Some(root) = root else {
        return content.to_owned();
    };
    if !file_path.ends_with(".md") || contained_relative(style, root, file_path).is_none() {
        return content.to_owned();
    }
    let Some(parts) = split(content) else {
        return content.to_owned();
    };
    let Some(front) = stamped_front_matter(parts.front, session) else {
        return content.to_owned();
    };
    let eol = if parts.opening.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    format!(
        "{}{}{}{}",
        parts.opening,
        front.replace('\n', eol),
        parts.closing,
        parts.rest
    )
}

struct Parts<'a> {
    opening: &'a str,
    front: &'a str,
    closing: &'a str,
    rest: &'a str,
}

/// Node's front matter pattern: an optional BOM, `---` and a line break, then the shortest text up to a line break and `---`
/// that is itself followed by a line break or the end. The earliest closing fence wins.
fn split(content: &str) -> Option<Parts<'_>> {
    let bare = content.strip_prefix('\u{feff}').unwrap_or(content);
    let after = bare.strip_prefix(FENCE)?;
    let line_end = if after.starts_with("\r\n") {
        2
    } else if after.starts_with('\n') {
        1
    } else {
        return None;
    };
    let opening_len = content.len() - bare.len() + FENCE.len() + line_end;
    let mut at = opening_len;
    while at <= content.len() {
        if content.is_char_boundary(at) {
            let tail = &content[at..];
            for newline in ["\r\n", "\n"] {
                let Some(after_fence) = tail
                    .strip_prefix(newline)
                    .and_then(|rest| rest.strip_prefix(FENCE))
                else {
                    continue;
                };
                if after_fence.is_empty()
                    || after_fence.starts_with("\r\n")
                    || after_fence.starts_with('\n')
                {
                    let closing_len = newline.len() + FENCE.len();
                    return Some(Parts {
                        opening: &content[..opening_len],
                        front: &content[opening_len..at],
                        closing: &tail[..closing_len],
                        rest: &tail[closing_len..],
                    });
                }
            }
        }
        at += 1;
    }
    None
}

/// The front matter as Node writes it after the stamp, lines joined by `\n`; None when Node leaves the file alone or this
/// port does not know the shape.
fn stamped_front_matter(front: &str, session: &str) -> Option<String> {
    let pairs = match yaml::parse(front)? {
        // No content: Node's `set` builds a real mapping, so the stamp is written.
        Parsed::Empty => vec![("metadata".to_owned(), Node::Map(Vec::new()))],
        Parsed::Doc(pairs) => pairs,
    };
    let mut pairs = pairs;
    let (_, node) = pairs.iter_mut().find(|(key, _)| key == "metadata")?;
    let Node::Map(entries) = node else {
        return None;
    };
    let origin = entries.iter().position(|(key, _)| key == "originSessionId");
    if origin.is_some_and(|at| entries[at].1.is_filled_text()) {
        return None;
    }
    entries.retain(|(key, _)| key != "node_type");
    entries.insert(
        0,
        (
            "node_type".to_owned(),
            Scalar::Text("memory".to_owned(), crate::memory_stamp_fold::Style::Plain),
        ),
    );
    match entries.iter().position(|(key, _)| key == "originSessionId") {
        Some(at) => entries[at].1 = entries[at].1.with_text(session),
        None => entries.push((
            "originSessionId".to_owned(),
            Scalar::Text(session.to_owned(), crate::memory_stamp_fold::Style::Plain),
        )),
    }
    Some(yaml::render(&pairs))
}

#[cfg(test)]
#[path = "memory_stamp_tests.rs"]
mod tests;
