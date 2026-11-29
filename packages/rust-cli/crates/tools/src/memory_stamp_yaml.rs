//! The front matter shapes the memory stamp can rewrite exactly: a block mapping of `key: value` lines (one-line plain,
//! single quoted or double quoted strings, booleans, nulls, plain integers) and one `metadata:` block of the same lines.
//! Everything else (comments, blank lines, flow collections, block scalars, anchors, tabs, folded values) is declined, and
//! the caller then writes the file untouched. A declined document is never stamped differently from Node: where Node would
//! report a YAML error it also writes the file untouched, so declining is always safe (specs/fork-rust-project-memory.md 6.3).

use crate::memory_stamp_fold::{self as fold, Place, Style};

/// One value, with the style to write it back in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scalar {
    /// A string and the style it was written in.
    Text(String, Style),
    /// A null, boolean or integer written as it was.
    Source(String),
    /// `key:` with nothing after it.
    Null,
}

/// One top-level value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Scalar(Scalar),
    Map(Vec<(String, Scalar)>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// No content at all: Node's `Document.set` then builds a real mapping.
    Empty,
    Doc(Vec<(String, Node)>),
}

/// A top-level scalar sits two spaces in, a `metadata` entry four.
const STEP: &str = "  ";

pub(crate) fn parse(front: &str) -> Option<Parsed> {
    let mut lines = Vec::new();
    for line in front.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.contains('\r') {
            return None;
        }
        lines.push(line);
    }
    if lines.iter().all(|line| line.trim_matches(' ').is_empty()) {
        return Some(Parsed::Empty);
    }
    let mut pairs: Vec<(String, Node)> = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let (key, value) = split_line(lines[at], 0)?;
        if pairs.iter().any(|(existing, _)| *existing == key) {
            return None;
        }
        at += 1;
        let scalar = parse_value(value)?;
        if scalar != Scalar::Null || !lines.get(at).is_some_and(|line| line.starts_with(' ')) {
            pairs.push((key, Node::Scalar(scalar)));
            continue;
        }
        if key != "metadata" {
            return None;
        }
        let indent = lines[at].len() - lines[at].trim_start_matches(' ').len();
        let mut entries: Vec<(String, Scalar)> = Vec::new();
        while at < lines.len() && lines[at].starts_with(' ') {
            let (child, value) = split_line(lines[at], indent)?;
            if entries.iter().any(|(existing, _)| *existing == child) {
                return None;
            }
            entries.push((child, parse_value(value)?));
            at += 1;
        }
        pairs.push((key, Node::Map(entries)));
    }
    Some(Parsed::Doc(pairs))
}

/// `key: value` at exactly `indent` spaces: the key and the value text with the spaces around it removed.
fn split_line(line: &str, indent: usize) -> Option<(String, &str)> {
    let body = line.strip_prefix(&" ".repeat(indent))?;
    let first = body.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let key_len = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(body.len());
    let (key, rest) = body.split_at(key_len);
    let value = rest.strip_prefix(':')?;
    if !value.is_empty() && !value.starts_with(' ') {
        return None;
    }
    // A key such as `true` would be written back quoted.
    if fold::is_null(key) || fold::is_bool(key) {
        return None;
    }
    Some((key.to_owned(), value.trim_matches(' ')))
}

fn parse_value(text: &str) -> Option<Scalar> {
    if text.is_empty() {
        return Some(Scalar::Null);
    }
    if text.chars().any(unsupported_char) {
        return None;
    }
    match text.chars().next()? {
        '\'' => single(text).map(|value| Scalar::Text(value, Style::Single)),
        '"' => double(text).map(|value| Scalar::Text(value, Style::Double)),
        _ => plain(text),
    }
}

/// Control characters, the C1 range, the Unicode line separators and tabs: left to Node.
fn unsupported_char(c: char) -> bool {
    c < ' '
        || ('\u{7f}'..='\u{9f}').contains(&c)
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

fn single(text: &str) -> Option<String> {
    let mut value = String::new();
    let mut chars = text[1..].chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            value.push(c);
        } else if chars.peek() == Some(&'\'') {
            chars.next();
            value.push('\'');
        } else {
            return chars.next().is_none().then_some(value);
        }
    }
    None
}

/// Only the escapes of the quote and the backslash: any other escape is left to Node.
fn double(text: &str) -> Option<String> {
    let mut value = String::new();
    let mut chars = text[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                escaped @ ('"' | '\\') => value.push(escaped),
                _ => return None,
            },
            '"' => return chars.next().is_none().then_some(value),
            other => value.push(other),
        }
    }
    None
}

fn plain(text: &str) -> Option<Scalar> {
    let first = text.chars().next()?;
    if matches!(
        first,
        ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`'
    ) {
        return None;
    }
    if matches!(first, '?' | '-' | ':') && text[1..].chars().next().is_none_or(|c| c == ' ') {
        return None;
    }
    if text.starts_with("---") || text.starts_with("...") {
        return None;
    }
    // `: ` makes a nested mapping, a trailing `:` an implicit key, ` #` a comment.
    if text.contains(": ") || text.ends_with(':') || text.contains(" #") {
        return None;
    }
    if fold::is_null(text) || fold::is_bool(text) {
        return Some(Scalar::Source(text.to_owned()));
    }
    if fold::is_number(text) {
        return canonical_integer(text).then(|| Scalar::Source(text.to_owned()));
    }
    Some(Scalar::Text(text.to_owned(), Style::Plain))
}

/// An integer that `Document.toString()` writes back as it was read.
fn canonical_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    digits == "0" && text == "0"
        || (!digits.starts_with('0')
            && !digits.is_empty()
            && digits.len() <= 15
            && digits.bytes().all(|b| b.is_ascii_digit()))
}

impl Scalar {
    /// A non-empty string: Node leaves a file with such an `originSessionId` alone.
    pub(crate) fn is_filled_text(&self) -> bool {
        matches!(self, Self::Text(value, _) if !value.is_empty())
    }

    /// The same node holding `value`: a quoted scalar keeps its quote style (Node assigns into the existing node).
    pub(crate) fn with_text(&self, value: &str) -> Self {
        match self {
            Self::Text(_, style @ (Style::Single | Style::Double)) => {
                Self::Text(value.to_owned(), *style)
            }
            _ => Self::Text(value.to_owned(), Style::Plain),
        }
    }

    fn render(&self, key: &str, indent: &str) -> Option<String> {
        match self {
            Self::Null => Some(String::new()),
            Self::Source(text) => Some(text.clone()),
            Self::Text(value, style) => fold::scalar(
                value,
                *style,
                Place {
                    indent,
                    at_start: key.encode_utf16().count() + 2,
                },
            ),
        }
    }
}

/// The document as `Document.toString()` writes it, without the final line break, lines joined by `\n`.
pub(crate) fn render(pairs: &[(String, Node)]) -> Option<String> {
    let mut lines = Vec::new();
    for (key, node) in pairs {
        match node {
            Node::Scalar(scalar) => lines.push(pair_line(key, scalar, STEP)?),
            Node::Map(entries) => {
                lines.push(format!("{key}:"));
                let nested = format!("{STEP}{STEP}");
                for (child, scalar) in entries {
                    lines.push(format!("{STEP}{}", pair_line(child, scalar, &nested)?));
                }
            }
        }
    }
    Some(lines.join("\n"))
}

fn pair_line(key: &str, scalar: &Scalar, indent: &str) -> Option<String> {
    Some(match scalar.render(key, indent)? {
        text if text.is_empty() => format!("{key}:"),
        text => format!("{key}: {text}"),
    })
}
