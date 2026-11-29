//! A port of the block lexer of `marked` 16.4 as Node calls it for the MEMORY.md index: `new Lexer({ gfm: false }).lex(text)`
//! (core `memory/index-content.ts`, `stripTopLevelMarkdownHtmlComments`). Only the top-level tokens and their `raw` text
//! matter there, so inline lexing and the token text are left out. The regexes are the ones marked builds, kept verbatim and
//! run by `regress` (ECMAScript semantics: look-ahead, back references). The tokenizers (`space`, `code`, `fences`,
//! `heading`, `hr`, `blockquote`, `list`, `html`, `def`, `lheading`, `paragraph`, `text`) and `blockTokens` follow marked's
//! code, including the places where raw text is merged into the previous token or dropped (a repeated link definition).
//!
//! Known difference: positions that marked counts in UTF-16 units are counted in characters here (`slice` of a list item's
//! continuation lines); only text outside the Basic Multilingual Plane inside a list item can tell them apart, and that text
//! only feeds the nested lexing that registers link definitions.

use std::collections::HashSet;
use std::sync::OnceLock;

use regress::Regex;

use crate::js::{is_js_space, trim_js};

/// The token kinds the top level cares about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Space,
    Code,
    Heading,
    Hr,
    Blockquote,
    List,
    Html,
    Def,
    Paragraph,
    Text,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub kind: Kind,
    pub raw: String,
}

/// marked's tag list for html blocks of type 6.
const TAGS: &str = "address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset|h[1-6]|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|meta|nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul";
const BULLET: &str = r"(?:[*+-]|\d{1,9}[.)])";
const COMMENT: &str = r"<!--(?:-?>|[\s\S]*?(?:-->|$))";
const ATTRIBUTE: &str =
    r#" +[a-zA-Z:_][\w.:-]*(?: *= *"[^"\n]*"| *= *'[^'\n]*'| *= *[^\s"'=<>`]+)?"#;
const LABEL: &str = r"(?!\s*\])(?:\\[\s\S]|[^\[\]\\])+";
const TITLE: &str = r#"(?:"(?:\\"?|[^"\\])*"|'[^'\n]*(?:\n[^'\n]+)*\n?'|\([^()]*\))"#;

/// marked's `edit(regex).replace(name, value)`: the first occurrence of `name` is replaced by `value` with its carets
/// removed (a `^` not preceded by `[`).
struct Edit(String);

impl Edit {
    fn new(source: &str) -> Self {
        Self(source.to_owned())
    }

    fn replace(mut self, name: &str, value: &str) -> Self {
        let value = strip_carets(value);
        if let Some(at) = self.0.find(name) {
            self.0.replace_range(at..at + name.len(), &value);
        }
        self
    }

    fn replace_all(mut self, name: &str, value: &str) -> Self {
        let value = strip_carets(value);
        self.0 = self.0.replace(name, &value);
        self
    }
}

fn strip_carets(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut previous: Option<char> = None;
    for c in value.chars() {
        if c == '^' && previous != Some('[') {
            previous = Some(c);
            continue;
        }
        out.push(c);
        previous = Some(c);
    }
    out
}

fn compile(source: &str, flags: &str) -> Option<Regex> {
    Regex::with_flags(source, flags).ok()
}

pub(crate) struct Rules {
    newline: Regex,
    code: Regex,
    fences: Regex,
    heading: Regex,
    hr: Regex,
    blockquote: Regex,
    list: Regex,
    html: Regex,
    def: Regex,
    lheading: Regex,
    paragraph: Regex,
    text: Regex,
    blockquote_start: Regex,
    blockquote_setext: Regex,
    blockquote_strip: Regex,
    /// The item regex of each bullet (`\-`, `\*`, `\+`, `\d{1,9}\.`, `\d{1,9}\)`), compiled once: building regexes per
    /// list item made a large index minutes slow.
    item_bullets: std::collections::HashMap<String, Regex>,
    /// The continuation regexes by indent width 0..=3.
    item_rules: Vec<ItemRules>,
}

impl Rules {
    fn build() -> Option<Self> {
        let hr = r"^ {0,3}((?:-[\t ]*){3,}|(?:_[ \t]*){3,}|(?:\*[ \t]*){3,})(?:\n+|$)";
        let paragraph_source = Edit::new(
            r"^([^\n]+(?:\n(?!hr|heading|lheading|blockquote|fences|list|html|table| +\n)[^\n]+)*)",
        )
        .replace("hr", hr)
        .replace("heading", r" {0,3}#{1,6}(?:\s|$)")
        .replace("|lheading", "")
        .replace("|table", "")
        .replace("blockquote", " {0,3}>")
        .replace("fences", " {0,3}(?:`{3,}(?=[^`\\n]*\\n)|~{3,})[^\\n]*\\n")
        .replace("list", " {0,3}(?:[*+-]|1[.)]) ")
        .replace(
            "html",
            "</?(?:tag)(?: +|\\n|/?>)|<(?:script|pre|style|textarea|!--)",
        )
        .replace("tag", TAGS)
        .0;
        let blockquote = Edit::new(r"^( {0,3}> ?(paragraph|[^\n]*)(?:\n|$))+")
            .replace("paragraph", &paragraph_source)
            .0;
        let list = Edit::new(r"^( {0,3}bull)([ \t][^\n]+?)?(?:\n|$)")
            .replace_all("bull", BULLET)
            .0;
        let html = Edit::new(
            "^ {0,3}(?:<(script|pre|style|textarea)[\\s>][\\s\\S]*?(?:</\\1>[^\\n]*\\n+|$)|comment[^\\n]*(\\n+|$)|<\\?[\\s\\S]*?(?:\\?>\\n*|$)|<![A-Z][\\s\\S]*?(?:>\\n*|$)|<!\\[CDATA\\[[\\s\\S]*?(?:\\]\\]>\\n*|$)|</?(tag)(?: +|\\n|/?>)[\\s\\S]*?(?:(?:\\n[ \t]*)+\\n|$)|<(?!script|pre|style|textarea)([a-z][\\w-]*)(?:attribute)*? */?>(?=[ \\t]*(?:\\n|$))[\\s\\S]*?(?:(?:\\n[ \t]*)+\\n|$)|</(?!script|pre|style|textarea)[a-z][\\w-]*\\s*>(?=[ \\t]*(?:\\n|$))[\\s\\S]*?(?:(?:\\n[ \t]*)+\\n|$))",
        )
        .replace("comment", COMMENT)
        .replace("tag", TAGS)
        .replace("attribute", ATTRIBUTE)
        .0;
        let def = Edit::new(r"^ {0,3}\[(label)\]: *(?:\n[ \t]*)?([^<\s][^\s]*|<.*?>)(?:(?: +(?:\n[ \t]*)?| *\n[ \t]*)(title))? *(?:\n+|$)")
            .replace("label", LABEL)
            .replace("title", TITLE)
            .0;
        let lheading = Edit::new(r"^(?!bull |blockCode|fences|blockquote|heading|html|table)((?:.|\n(?!\s*?\n|bull |blockCode|fences|blockquote|heading|html|table))+?)\n {0,3}(=+|-+) *(?:\n+|$)")
            .replace_all("bull", BULLET)
            .replace_all("blockCode", r"(?: {4}| {0,3}\t)")
            .replace_all("fences", r" {0,3}(?:`{3,}|~{3,})")
            .replace_all("blockquote", r" {0,3}>")
            .replace_all("heading", r" {0,3}#{1,6}")
            .replace_all("html", r" {0,3}<[^\n>]+>\n")
            .replace_all("|table", "")
            .0;
        Some(Self {
            newline: compile(r"^(?:[ \t]*(?:\n|$))+", "")?,
            code: compile(r"^((?: {4}| {0,3}\t)[^\n]+(?:\n(?:[ \t]*(?:\n|$))*)?)+", "")?,
            fences: compile(
                r"^ {0,3}(`{3,}(?=[^`\n]*(?:\n|$))|~{3,})([^\n]*)(?:\n|$)(?:|([\s\S]*?)(?:\n|$))(?: {0,3}\1[~`]* *(?=\n|$)|$)",
                "",
            )?,
            heading: compile(r"^ {0,3}(#{1,6})(?=\s|$)(.*)(?:\n+|$)", "")?,
            hr: compile(hr, "")?,
            blockquote: compile(&blockquote, "")?,
            list: compile(&list, "")?,
            html: compile(&html, "i")?,
            def: compile(&def, "")?,
            lheading: compile(&lheading, "")?,
            paragraph: compile(&paragraph_source, "")?,
            text: compile(r"^[^\n]+", "")?,
            blockquote_start: compile(r"^ {0,3}>", "")?,
            blockquote_setext: compile(r"\n {0,3}((?:=+|-+) *)(?=\n|$)", "")?,
            blockquote_strip: compile(r"^ {0,3}>[ \t]?", "m")?,
            item_bullets: [r"\-", r"\*", r"\+", r"\d{1,9}\.", r"\d{1,9}\)"]
                .into_iter()
                .map(|pattern| {
                    compile(
                        &format!(r"^( {{0,3}}{pattern})((?:[\t ][^\n]*)?(?:\n|$))"),
                        "",
                    )
                    .map(|regex| (pattern.to_owned(), regex))
                })
                .collect::<Option<_>>()?,
            item_rules: (0..=3).map(ItemRules::new).collect(),
        })
    }
}

pub(crate) fn rules() -> Option<&'static Rules> {
    static CELL: OnceLock<Option<Rules>> = OnceLock::new();
    CELL.get_or_init(Rules::build).as_ref()
}

/// The regexes of a list item's continuation (marked's `other.*Regex(l)` helpers), built per indent.
struct ItemRules {
    next_bullet: Option<Regex>,
    hr: Option<Regex>,
    fences: Option<Regex>,
    heading: Option<Regex>,
    html: Option<Regex>,
}

impl ItemRules {
    fn new(width: usize) -> Self {
        Self {
            next_bullet: compile(
                &format!(r"^ {{0,{width}}}(?:[*+-]|\d{{1,9}}[.)])((?:[ \t][^\n]*)?(?:\n|$))"),
                "",
            ),
            hr: compile(
                &format!(r"^ {{0,{width}}}((?:- *){{3,}}|(?:_ *){{3,}}|(?:\* *){{3,}})(?:\n+|$)"),
                "",
            ),
            fences: compile(&format!(r"^ {{0,{width}}}(?:```|~~~)"), ""),
            heading: compile(&format!(r"^ {{0,{width}}}#"), ""),
            html: compile(&format!(r"^ {{0,{width}}}<(?:[a-z].*>|!--)"), "i"),
        }
    }
}

fn is_match(regex: Option<&Regex>, text: &str) -> bool {
    regex.is_some_and(|regex| exec(regex, text).is_some())
}

/// The match of `regex` at the start of `text`: the whole text matched and the ranges of the groups.
struct Hit {
    whole: usize,
    groups: Vec<Option<std::ops::Range<usize>>>,
}

fn exec(regex: &Regex, text: &str) -> Option<Hit> {
    let found = regex.find(text)?;
    if found.start() != 0 {
        return None;
    }
    Some(Hit {
        whole: found.end(),
        groups: found.captures,
    })
}

impl Hit {
    fn group<'a>(&self, text: &'a str, index: usize) -> Option<&'a str> {
        self.groups
            .get(index - 1)
            .and_then(Option::as_ref)
            .map(|range| &text[range.clone()])
    }
}

/// The html block rule for a block that opens with a comment, without the regex. regress costs O(length of the rest of the
/// text) for every successful match of the html pattern, which made a large index with a comment every few entries quadratic.
/// When the text starts with up to three spaces and `<!--`, no alternative before the comment one can match (they need
/// `<script`, `<pre`, `<style` or `<textarea`), so the pattern is the comment alternative alone:
/// `<!--(?:-?>|[\s\S]*?(?:-->|$))[^\n]*(\n+|$)`. Returns the length of the match; tests compare it with the regex.
fn comment_block(text: &str) -> Option<usize> {
    let indent = text.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 || !text[indent..].starts_with("<!--") {
        return None;
    }
    let after_open = indent + 4;
    let rest = &text[after_open..];
    let mut end = if rest.starts_with('>') {
        after_open + 1
    } else if rest.starts_with("->") {
        after_open + 2
    } else {
        rest.find("-->")
            .map_or(text.len(), |at| after_open + at + 3)
    };
    // `[^\n]*`, then one or more newlines or the end of the text.
    end += text[end..].find('\n').unwrap_or(text.len() - end);
    end += text[end..]
        .bytes()
        .take_while(|byte| *byte == b'\n')
        .count();
    Some(end)
}

#[cfg(test)]
pub(crate) fn comment_block_for_tests(text: &str) -> Option<usize> {
    comment_block(text)
}

#[cfg(test)]
pub(crate) fn html_regex_for_tests(text: &str) -> Option<usize> {
    rules()
        .and_then(|rules| exec(&rules.html, text))
        .map(|hit| hit.whole)
}

fn rtrim_newlines(text: &str) -> &str {
    text.trim_end_matches('\n')
}

fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or_default()
}

/// `text.substring(n)` for a length counted in the text's own characters (a byte index inside the text).
fn after(text: &str, skip: usize) -> &str {
    text.get(skip..).unwrap_or_default()
}

/// `text.slice(n)` counted in characters.
fn slice_chars(text: &str, skip: usize) -> &str {
    match text.char_indices().nth(skip) {
        Some((at, _)) => &text[at..],
        None => "",
    }
}

/// JS `search(/[^ ]/)`: the index of the first character that is not a space, -1 when there is none.
fn first_non_space(text: &str) -> Option<usize> {
    text.chars().position(|c| c != ' ')
}

struct Lexer<'r> {
    rules: &'r Rules,
    links: HashSet<String>,
    top: bool,
    /// How many `block_tokens` calls are open (a quote or a list item nests the lexer).
    depth: usize,
    /// Set when the nesting went past [`MAX_DEPTH`]: the result is not trusted.
    too_deep: bool,
}

/// marked recurses without a limit and throws a `RangeError` when the JS stack is gone, which Node's index read reports as
/// unreadable. A native stack overflow would abort the process here, so past this depth the lexer gives up and the text is
/// left as it is (comments included). Real indexes nest two or three levels.
const MAX_DEPTH: usize = 48;

impl Lexer<'_> {
    fn block_tokens(&mut self, source: &str, tokens: &mut Vec<Token>, merge: bool) {
        if self.depth >= MAX_DEPTH {
            self.too_deep = true;
            return;
        }
        self.depth += 1;
        self.block_tokens_at_depth(source, tokens, merge);
        self.depth -= 1;
    }

    fn block_tokens_at_depth(&mut self, source: &str, tokens: &mut Vec<Token>, mut merge: bool) {
        let mut src = source;
        while !src.is_empty() {
            if let Some(hit) = exec(&self.rules.newline, src).filter(|hit| hit.whole > 0) {
                let raw = &src[..hit.whole];
                src = &src[hit.whole..];
                match tokens.last_mut() {
                    Some(last) if raw.len() == 1 => last.raw.push('\n'),
                    _ => tokens.push(Token {
                        kind: Kind::Space,
                        raw: raw.to_owned(),
                    }),
                }
                continue;
            }
            if let Some(hit) = exec(&self.rules.code, src) {
                let raw = &src[..hit.whole];
                src = &src[hit.whole..];
                match tokens.last_mut() {
                    Some(last) if matches!(last.kind, Kind::Paragraph | Kind::Text) => {
                        join(last, raw);
                    }
                    _ => tokens.push(Token {
                        kind: Kind::Code,
                        raw: raw.to_owned(),
                    }),
                }
                continue;
            }
            if let Some(token) = self.simple(src) {
                src = &src[token.raw.len()..];
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.blockquote(src) {
                src = &src[token.raw.len()..];
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.list(src) {
                src = &src[token.raw.len()..];
                tokens.push(token);
                continue;
            }
            let comment = comment_block(src);
            if let Some(whole) =
                comment.or_else(|| exec(&self.rules.html, src).map(|hit| hit.whole))
            {
                let raw = &src[..whole];
                src = &src[whole..];
                tokens.push(Token {
                    kind: Kind::Html,
                    raw: raw.to_owned(),
                });
                continue;
            }
            if let Some(hit) = exec(&self.rules.def, src) {
                let raw = &src[..hit.whole];
                let tag = hit
                    .group(src, 1)
                    .map(|label| collapse_spaces(&label.to_lowercase()))
                    .unwrap_or_default();
                src = &src[hit.whole..];
                match tokens.last_mut() {
                    Some(last) if matches!(last.kind, Kind::Paragraph | Kind::Text) => {
                        join(last, raw);
                    }
                    _ => {
                        // A repeated definition is dropped with its raw text, as in marked.
                        if self.links.insert(tag) {
                            tokens.push(Token {
                                kind: Kind::Def,
                                raw: raw.to_owned(),
                            });
                        }
                    }
                }
                continue;
            }
            if let Some(hit) = exec(&self.rules.lheading, src) {
                let raw = &src[..hit.whole];
                src = &src[hit.whole..];
                tokens.push(Token {
                    kind: Kind::Heading,
                    raw: raw.to_owned(),
                });
                continue;
            }
            if self.top
                && let Some(hit) = exec(&self.rules.paragraph, src)
            {
                let raw = &src[..hit.whole];
                src = &src[hit.whole..];
                match tokens.last_mut() {
                    Some(last) if merge && last.kind == Kind::Paragraph => join(last, raw),
                    _ => tokens.push(Token {
                        kind: Kind::Paragraph,
                        raw: raw.to_owned(),
                    }),
                }
                merge = false;
                continue;
            }
            if let Some(hit) = exec(&self.rules.text, src) {
                let raw = &src[..hit.whole];
                src = &src[hit.whole..];
                match tokens.last_mut() {
                    Some(last) if last.kind == Kind::Text => join(last, raw),
                    _ => tokens.push(Token {
                        kind: Kind::Text,
                        raw: raw.to_owned(),
                    }),
                }
                continue;
            }
            // marked throws "Infinite loop on byte" here. Nothing the regexes above leave unmatched can reach it
            // (`text` takes any non-empty line); stop instead of looping.
            break;
        }
        self.top = true;
    }

    /// Fences, heading and hr: tokens whose raw text is the match.
    fn simple(&mut self, src: &str) -> Option<Token> {
        if let Some(hit) = exec(&self.rules.fences, src) {
            return Some(Token {
                kind: Kind::Code,
                raw: src[..hit.whole].to_owned(),
            });
        }
        if let Some(hit) = exec(&self.rules.heading, src) {
            return Some(Token {
                kind: Kind::Heading,
                raw: src[..hit.whole].to_owned(),
            });
        }
        if let Some(hit) = exec(&self.rules.hr, src) {
            // The hr token's raw drops the trailing newlines; they come back as a space token.
            return Some(Token {
                kind: Kind::Hr,
                raw: rtrim_newlines(&src[..hit.whole]).to_owned(),
            });
        }
        None
    }

    fn blockquote(&mut self, src: &str) -> Option<Token> {
        let hit = exec(&self.rules.blockquote, src)?;
        let whole = rtrim_newlines(&src[..hit.whole]);
        let mut lines: Vec<String> = whole.split('\n').map(str::to_owned).collect();
        let mut raw = String::new();
        let mut inner: Vec<Token> = Vec::new();
        while !lines.is_empty() {
            let mut started = false;
            let mut taken: Vec<&str> = Vec::new();
            let mut used = 0;
            for line in &lines {
                if is_match(Some(&self.rules.blockquote_start), line) {
                    taken.push(line);
                    started = true;
                } else if !started {
                    taken.push(line);
                } else {
                    break;
                }
                used += 1;
            }
            let joined = taken.join("\n");
            lines.drain(..used);
            let content = self.strip_quote_markers(&joined);
            raw = if raw.is_empty() {
                joined
            } else {
                format!("{raw}\n{joined}")
            };
            let saved = self.top;
            self.top = true;
            self.block_tokens(&content, &mut inner, true);
            self.top = saved;
            if lines.is_empty() {
                break;
            }
            // With no token yet the loop simply goes on with the remaining lines, as marked does.
            let Some((kind, old)) = inner.last().map(|last| (last.kind, last.raw.clone())) else {
                continue;
            };
            match kind {
                Kind::Code => break,
                Kind::Blockquote => {
                    let rest = format!("{old}\n{}", lines.join("\n"));
                    let Some(replacement) = self.blockquote(&rest) else {
                        break;
                    };
                    raw.truncate(raw.len().saturating_sub(old.len()));
                    raw.push_str(&replacement.raw);
                    if let Some(slot) = inner.last_mut() {
                        *slot = replacement;
                    }
                    break;
                }
                Kind::List => {
                    let rest = format!("{old}\n{}", lines.join("\n"));
                    let Some(replacement) = self.list(&rest) else {
                        break;
                    };
                    raw.truncate(raw.len().saturating_sub(old.len()));
                    raw.push_str(&replacement.raw);
                    let consumed = replacement.raw.len();
                    if let Some(slot) = inner.last_mut() {
                        *slot = replacement;
                    }
                    lines = after(&rest, consumed)
                        .split('\n')
                        .map(str::to_owned)
                        .collect();
                }
                _ => {}
            }
        }
        Some(Token {
            kind: Kind::Blockquote,
            raw,
        })
    }

    /// `blockquoteSetextReplace` then `blockquoteSetextReplace2`: the quote's content with its `>` markers removed.
    fn strip_quote_markers(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for found in self.rules.blockquote_setext.find_iter(text) {
            out.push_str(&text[at..found.start()]);
            out.push_str("\n    ");
            if let Some(range) = found.group(1) {
                out.push_str(&text[range]);
            }
            at = found.end();
        }
        out.push_str(&text[at..]);
        let mut stripped = String::with_capacity(out.len());
        let mut at = 0;
        for found in self.rules.blockquote_strip.find_iter(&out) {
            stripped.push_str(&out[at..found.start()]);
            at = found.end();
        }
        stripped.push_str(&out[at..]);
        stripped
    }

    fn list(&mut self, source: &str) -> Option<Token> {
        let first = exec(&self.rules.list, source)?;
        let bullet = trim_js(first.group(source, 1).unwrap_or_default());
        let ordered = bullet.chars().count() > 1;
        let pattern = if ordered {
            let last = bullet.chars().last().unwrap_or('.');
            format!("\\d{{1,9}}\\{last}")
        } else {
            format!("\\{bullet}")
        };
        let rules = self.rules;
        let item_regex = rules.item_bullets.get(&pattern)?;
        let mut rest = source;
        let mut raw = String::new();
        let mut items: Vec<(String, String)> = Vec::new();
        while !rest.is_empty() {
            let Some(hit) = exec(item_regex, rest) else {
                break;
            };
            if is_match(Some(&self.rules.hr), rest) {
                break;
            }
            let mut item_raw = rest[..hit.whole].to_owned();
            rest = &rest[hit.whole..];
            let head_len = hit
                .groups
                .first()
                .and_then(Option::as_ref)
                .map_or(0, std::iter::ExactSizeIterator::len);
            let tail = hit
                .groups
                .get(1)
                .and_then(Option::as_ref)
                .map(|range| item_raw[range.clone()].to_owned())
                .unwrap_or_default();
            let mut first = replace_leading_tabs(first_line(&tail));
            let mut next = first_line(rest).to_owned();
            let mut blank = trim_js(&first).is_empty();
            let (mut text, indent) = if blank {
                (String::new(), head_len + 1)
            } else {
                let found = tail.chars().position(|c| c != ' ').unwrap_or(0);
                let found = if found > 4 { 1 } else { found };
                (slice_chars(&first, found).to_owned(), found + head_len)
            };
            let mut finished = false;
            if blank && is_blank_line(&next) {
                item_raw.push_str(&next);
                item_raw.push('\n');
                rest = after(rest, next.len() + 1);
                finished = true;
            }
            if !finished {
                let around = &rules.item_rules[indent.saturating_sub(1).min(3)];
                while !rest.is_empty() {
                    let line = first_line(rest).to_owned();
                    next = line.clone();
                    let spaced = next.replace('\t', "    ");
                    if is_match(around.fences.as_ref(), &next)
                        || is_match(around.heading.as_ref(), &next)
                        || is_match(around.html.as_ref(), &next)
                        || is_match(around.next_bullet.as_ref(), &next)
                        || is_match(around.hr.as_ref(), &next)
                    {
                        break;
                    }
                    if first_non_space(&spaced).is_some_and(|at| at >= indent)
                        || trim_js(&next).is_empty()
                    {
                        text.push('\n');
                        text.push_str(slice_chars(&spaced, indent));
                    } else {
                        let spaced_first = first.replace('\t', "    ");
                        if blank
                            || first_non_space(&spaced_first).is_some_and(|at| at >= 4)
                            || is_match(around.fences.as_ref(), &first)
                            || is_match(around.heading.as_ref(), &first)
                            || is_match(around.hr.as_ref(), &first)
                        {
                            break;
                        }
                        text.push('\n');
                        text.push_str(&next);
                    }
                    if !blank && trim_js(&next).is_empty() {
                        blank = true;
                    }
                    item_raw.push_str(&line);
                    item_raw.push('\n');
                    rest = after(rest, line.len() + 1);
                    first = slice_chars(&spaced, indent).to_owned();
                }
            }
            raw.push_str(&item_raw);
            items.push((item_raw, text));
        }
        let (last_raw, last_text) = items.last_mut()?;
        *last_raw = last_raw.trim_end_matches(is_js_space).to_owned();
        *last_text = last_text.trim_end_matches(is_js_space).to_owned();
        let raw = raw.trim_end_matches(is_js_space).to_owned();
        // The items are lexed again only for the link definitions they register.
        for (_, text) in &items {
            self.top = false;
            let mut nested = Vec::new();
            self.block_tokens(text, &mut nested, false);
        }
        Some(Token {
            kind: Kind::List,
            raw,
        })
    }
}

fn is_blank_line(text: &str) -> bool {
    text.chars().all(|c| c == ' ' || c == '\t')
}

/// `^\t+` becomes three spaces per tab.
fn replace_leading_tabs(text: &str) -> String {
    let tabs = text.chars().take_while(|c| *c == '\t').count();
    format!("{}{}", " ".repeat(3 * tabs), &text[tabs..])
}

/// Text appended to the previous paragraph or text token, on a new line unless it already ends one.
fn join(last: &mut Token, raw: &str) {
    if !last.raw.ends_with('\n') {
        last.raw.push('\n');
    }
    last.raw.push_str(raw);
}

/// `replace(/\s+/g, " ")` on a lower-cased definition label.
fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.chars() {
        if is_js_space(c) {
            gap = true;
        } else {
            if gap {
                out.push(' ');
                gap = false;
            }
            out.push(c);
        }
    }
    if gap {
        out.push(' ');
    }
    out
}

/// `new Lexer({ gfm: false }).lex(text)` reduced to the top-level tokens. `None` when the regexes did not compile (a
/// build defect the unit tests would catch).
pub(crate) fn lex(text: &str) -> Option<Vec<Token>> {
    let rules = rules()?;
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lexer = Lexer {
        rules,
        links: HashSet::new(),
        top: true,
        depth: 0,
        too_deep: false,
    };
    let mut tokens = Vec::new();
    lexer.block_tokens(&normalized, &mut tokens, false);
    (!lexer.too_deep).then_some(tokens)
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;
