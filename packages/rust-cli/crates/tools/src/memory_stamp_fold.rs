//! The `yaml` package's string scalar output (v2.9.1, `stringify/foldFlowLines.js` and `stringifyString.js`) for the
//! default options, which the memory stamp must reproduce byte for byte: Node writes a stamped front matter back through
//! `Document.toString()`, and that folds every long scalar at 80 columns. Widths are UTF-16 units, as in JavaScript.

use std::collections::HashSet;

/// `lineWidth` and `minContentWidth` of the default `toString` options.
const LINE_WIDTH: usize = 80;
const MIN_CONTENT_WIDTH: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Flow,
    Quoted,
}

/// How a string scalar is written: the style it was parsed with (a new value takes a plain one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Plain,
    Single,
    Double,
}

/// Where the scalar sits: `indent` is the continuation indent (the pair's own indent plus one step), `at_start` the width of
/// `key:` plus one.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) indent: &'a str,
    pub(crate) at_start: usize,
}

/// `value` as a scalar of `style` in a block mapping value position (never a key, never inside a flow collection).
pub(crate) fn scalar(value: &str, style: Style, place: Place<'_>) -> Option<String> {
    match style {
        Style::Plain => plain(value, place),
        Style::Single => single_quoted(value, place),
        Style::Double => double_quoted(value, place),
    }
}

/// `plainString`: a value that would not read back as the same string is quoted instead. The caller never gives a value with a
/// line break or a document marker.
fn plain(value: &str, place: Place<'_>) -> Option<String> {
    if needs_quotes(value) || looks_like_other_type(value) {
        return quoted(value, place);
    }
    fold(value, place, Mode::Flow)
}

/// The first test of `plainString`: an indicator at the start, `: ` or ` #` inside, a trailing space or colon.
fn needs_quotes(value: &str) -> bool {
    let indicator = |c: char| {
        matches!(
            c,
            '\n' | '\t'
                | ' '
                | ','
                | '['
                | ']'
                | '{'
                | '}'
                | '#'
                | '&'
                | '*'
                | '!'
                | '|'
                | '>'
                | '\''
                | '"'
                | '%'
                | '@'
                | '`'
        )
    };
    if value.chars().next().is_some_and(indicator) {
        return true;
    }
    if matches!(value, "?" | "-")
        || ["? ", "?\t", "- ", "-\t"]
            .iter()
            .any(|start| value.starts_with(start))
    {
        return true;
    }
    if value
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '\n' | '\t' | ' ' | ':'))
    {
        return true;
    }
    let chars: Vec<char> = value.chars().collect();
    chars.windows(2).any(|pair| {
        (matches!(pair[0], '\n' | ':') && matches!(pair[1], ' ' | '\t'))
            || (matches!(pair[0], ' ' | '\t') && pair[1] == '\n')
            || (matches!(pair[0], '\n' | '\t' | ' ') && pair[1] == '#')
    })
}

/// `actualString`: the core schema would read the plain text back as a null, boolean or number.
fn looks_like_other_type(value: &str) -> bool {
    is_null(value) || is_bool(value) || is_number(value)
}

/// The null tag of the core schema.
pub(crate) fn is_null(value: &str) -> bool {
    matches!(value, "" | "~" | "null" | "Null" | "NULL")
}

/// The bool tag of the core schema.
pub(crate) fn is_bool(value: &str) -> bool {
    matches!(
        value,
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
    )
}

/// The int, octal, hex and float tags of the core schema.
pub(crate) fn is_number(value: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits(unsigned) {
        return true;
    }
    if value
        .strip_prefix("0o")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| (b'0'..=b'7').contains(&b)))
    {
        return true;
    }
    if value
        .strip_prefix("0x")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return true;
    }
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") || matches!(value, ".nan" | ".NaN" | ".NAN") {
        return true;
    }
    is_float(unsigned)
}

/// `[0-9]+`, `\.[0-9]+` or `[0-9]+\.[0-9]*` (an unsigned mantissa), and an optional exponent.
fn is_float(unsigned: &str) -> bool {
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], Some(&unsigned[at + 1..])),
        None => (unsigned, None),
    };
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let (integer, fraction) = match mantissa.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (mantissa, None),
    };
    if !digits(integer) || !fraction.is_none_or(digits) {
        return false;
    }
    let has_integer = !integer.is_empty();
    let has_fraction = fraction.is_some_and(|fraction| !fraction.is_empty());
    match exponent {
        Some(exponent) => {
            let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            let mantissa_ok = has_integer || has_fraction;
            mantissa_ok && !exponent.is_empty() && digits(exponent)
        }
        // Without an exponent a dot is required: `1.`, `1.5` and `.5`.
        None => match fraction {
            Some(_) => has_integer || has_fraction,
            None => false,
        },
    }
}

/// `quotedString` with the default options: a single quoted string when the value has a double quote and no single quote,
/// otherwise a double quoted one.
fn quoted(value: &str, place: Place<'_>) -> Option<String> {
    if value.contains('"') && !value.contains('\'') {
        single_quoted(value, place)
    } else {
        double_quoted(value, place)
    }
}

fn single_quoted(value: &str, place: Place<'_>) -> Option<String> {
    let text = format!("'{}'", value.replace('\'', "''"));
    fold(&text, place, Mode::Flow)
}

/// `doubleQuotedString` for a value without control characters: JSON's escapes only cover the quote and the backslash.
fn double_quoted(value: &str, place: Place<'_>) -> Option<String> {
    let text = format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
    fold(&text, place, Mode::Quoted)
}

/// `foldFlowLines` (the `flow` and `quoted` modes; the text has no line break).
fn fold(text: &str, place: Place<'_>, mode: Mode) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let indent_len = place.indent.encode_utf16().count();
    let end_step = (1 + MIN_CONTENT_WIDTH).max((1 + LINE_WIDTH).saturating_sub(indent_len));
    if units.len() <= end_step {
        return Some(text.to_owned());
    }
    let at = |index: isize| -> Option<u16> {
        usize::try_from(index)
            .ok()
            .and_then(|n| units.get(n).copied())
    };
    let (space, tab, newline, backslash) = (
        u16::from(b' '),
        u16::from(b'\t'),
        u16::from(b'\n'),
        u16::from(b'\\'),
    );
    let step = end_step as isize;
    let mut folds: Vec<isize> = Vec::new();
    let mut escaped: HashSet<isize> = HashSet::new();
    let mut end = LINE_WIDTH as isize - indent_len as isize;
    if place.at_start > LINE_WIDTH - 2_usize.max(MIN_CONTENT_WIDTH) {
        folds.push(0);
    } else {
        end = (LINE_WIDTH - place.at_start) as isize;
    }
    let mut split: Option<isize> = None;
    let mut prev: Option<u16> = None;
    let mut i: isize = -1;
    let (mut esc_start, mut esc_end) = (-1_isize, -1_isize);
    loop {
        i += 1;
        let Some(first) = at(i) else { break };
        let mut ch = Some(first);
        if mode == Mode::Quoted && first == backslash {
            esc_start = i;
            i += match at(i + 1).and_then(|next| u8::try_from(next).ok()) {
                Some(b'x') => 3,
                Some(b'u') => 5,
                Some(b'U') => 9,
                _ => 1,
            };
            esc_end = i;
        }
        if first == newline {
            end = i + indent_len as isize + step;
            split = None;
        } else {
            let next_breaks = at(i + 1).is_some_and(|n| n != space && n != newline && n != tab);
            if first == space
                && prev.is_some_and(|p| p != space && p != newline && p != tab)
                && next_breaks
            {
                split = Some(i);
            }
            if i >= end {
                if let Some(at_split) = split {
                    folds.push(at_split);
                    end = at_split + step;
                    split = None;
                } else if mode == Mode::Quoted {
                    // White space collected at the end may stretch past the line width.
                    let mut before = prev;
                    while before == Some(space) || before == Some(tab) {
                        before = ch;
                        i += 1;
                        ch = at(i);
                    }
                    // Account for the newline escape, but do not break a preceding escape.
                    let j = if i > esc_end + 1 {
                        i - 2
                    } else {
                        esc_start - 1
                    };
                    if escaped.contains(&j) {
                        return Some(text.to_owned());
                    }
                    folds.push(j);
                    escaped.insert(j);
                    end = j + step;
                    split = None;
                }
            }
        }
        prev = ch;
    }
    assemble(&units, &folds, &escaped, place.indent, mode, text)
}

/// The last step of `foldFlowLines`: cut the text at the folds.
fn assemble(
    units: &[u16],
    folds: &[isize],
    escaped: &HashSet<isize>,
    indent: &str,
    mode: Mode,
    text: &str,
) -> Option<String> {
    if folds.is_empty() {
        return Some(text.to_owned());
    }
    // JavaScript cuts between UTF-16 units, so a long run of characters outside the BMP can be cut inside one. Node then writes
    // a lone surrogate, which a Rust string cannot hold: decline the stamp instead of writing something else.
    let splits_a_pair = |at: isize| {
        usize::try_from(at)
            .ok()
            .filter(|at| *at > 0 && *at < units.len())
            .is_some_and(|at| {
                (0xd800..0xdc00).contains(&units[at - 1]) && (0xdc00..0xe000).contains(&units[at])
            })
    };
    if folds
        .iter()
        .any(|fold| splits_a_pair(*fold) || splits_a_pair(*fold + 1))
    {
        return None;
    }
    let slice = |from: isize, to: isize| {
        let from = usize::try_from(from).unwrap_or(0).min(units.len());
        let to = usize::try_from(to).unwrap_or(0).min(units.len());
        String::from_utf16_lossy(&units[from..to.max(from)])
    };
    let length = units.len() as isize;
    let mut result = slice(0, folds[0]);
    for (index, fold) in folds.iter().enumerate() {
        // JavaScript's `folds[i + 1] || text.length`: a missing entry and a zero both mean the end.
        let end = match folds.get(index + 1) {
            Some(next) if *next != 0 => *next,
            _ => length,
        };
        if *fold == 0 {
            result = format!("\n{indent}{}", slice(0, end));
        } else {
            if mode == Mode::Quoted && escaped.contains(fold) {
                result.push_str(&slice(*fold, *fold + 1));
                result.push('\\');
            }
            result.push_str(&format!("\n{indent}{}", slice(*fold + 1, end)));
        }
    }
    Some(result)
}
