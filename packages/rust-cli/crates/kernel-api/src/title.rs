//! 会话标题的公共规则（docs/specs/rust-cli/titles.md §4）。node-store 写 `first_input` 标题、会话 actor
//! 更新内存里的标题都用这里的函数（唯一定义）。

use rust_cli_base::js::string::collapse_spaces;
use rust_cli_base::text;

/// 没有可用标题时的缺省（Node `titleFromInput` 的空输入）：fork 的原会话还没有标题时用它（F55：以前这里、session 与
/// node-store 的 fork 各写一份）。Fork: a blank first input takes [`PLACEHOLDER`] instead, like Node.
pub const UNTITLED: &str = "Untitled session";
/// Fork: the title of a session whose first input had no text (an attachment-only message), source `default`, until a
/// real input replaces it (Node `persistSession`, specs/fork-rust-agent-parity.md, Blank first input title).
pub const PLACEHOLDER: &str = "New session";
/// Fork: where a session title came from (Node `titleSource`). The store, the session actor's events and the
/// protocol's views all carry it, so a renamed session never reads as `generated` (Node keeps `custom` sticky).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The placeholder before any real input ([`PLACEHOLDER`] or an empty title).
    Default,
    /// The first input's title ([`from_input`]).
    FirstInput,
    /// A generated title; also what an unknown stored value reads as (Node `normalizeStoredTitleSource`).
    #[default]
    Generated,
    /// A user rename or a hook title.
    Custom,
}

impl Source {
    /// The stored `title_source` column; anything unknown is `Generated`, as Node normalizes it.
    pub fn stored(value: &str) -> Self {
        match value {
            "default" => Self::Default,
            "first_input" => Self::FirstInput,
            "custom" => Self::Custom,
            _ => Self::Generated,
        }
    }

    /// The App's three-valued `titleSource` (Node `normalizeStoredTitleSource`, the v4 projection's
    /// `onSessionTitleUpdated`): `first_input` shows as `generated`.
    pub fn shown(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Custom => "custom",
            Self::FirstInput | Self::Generated => "generated",
        }
    }

    /// Without a known source: an empty title is `Default`, any other `Generated`.
    pub fn derived(title: &str) -> Self {
        if title.is_empty() {
            Self::Default
        } else {
            Self::Generated
        }
    }
}

/// 临时标题最多这么多个 UTF-16 码元（超过时截断加 `...`，titles.md §4）。
const MAX_TITLE_UNITS: usize = 60;

/// Node `titleFromInput`：首条输入的临时标题（`first_input`）。`trim` 后把 `\s+` 压成一个空格；为空时
/// `Untitled session`；超过 60 个 UTF-16 码元时截到 57 个再加 `...`。
///
/// 已知差异：截断点落在代理对中间时，Node 留下孤立的代理项，这里不拆字符（少半个字符）。
pub fn from_input(input: &str) -> String {
    // 压空白只定义在 base（F58：以前这里、session 与 base 的 `sanitize_message` 各写一份）。
    let compact = collapse_spaces(input);
    if compact.is_empty() {
        return UNTITLED.into();
    }
    // 截断加省略号只定义在 base 的 `text`。
    text::truncate_utf16(&compact, MAX_TITLE_UNITS).into_owned()
}

#[path = "title_seed.rs"]
mod seed;
pub use seed::seed;

/// The input as the user typed it: a skill command tag back to `/<name> <args>`, bash mode to `! <command>`, without
/// the fork's attachment reminders. The stored message text and the first-input title both start from it.
pub fn shown_input(text: &str) -> String {
    crate::user_command::display(text)
        .or_else(|| crate::user_input::display(text))
        .or_else(|| crate::prompt_attachment::display(text))
        .unwrap_or_else(|| text.to_owned())
}

/// The title of a fork of a session titled `parent` (Node `buildForkedSessionInput`, specs/fork-rust-fork-title.md): a
/// trailing `(<digits>)` is raised by one, otherwise `(2)` is appended. A parent that has no title yet reads as
/// [`UNTITLED`]. The one definition: the session actor, the node-store fork and the in-memory store call it.
pub fn fork_title(parent: &str) -> String {
    let parent = if parent.is_empty() { UNTITLED } else { parent };
    if let Some(body) = parent.strip_suffix(')')
        && let Some(open) = body.rfind('(')
    {
        let digits = &body[open + 1..];
        if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return format!("{}({})", &body[..open], increment(digits));
        }
    }
    format!("{parent}(2)")
}

/// `digits` plus one, as decimal text of any length (Node reads the number as a `BigInt`; leading zeros do not survive).
fn increment(digits: &str) -> String {
    let mut number: Vec<u8> = digits.trim_start_matches('0').bytes().collect();
    let mut index = number.len();
    loop {
        if index == 0 {
            number.insert(0, b'1');
            break;
        }
        index -= 1;
        if number[index] == b'9' {
            number[index] = b'0';
        } else {
            number[index] += 1;
            break;
        }
    }
    String::from_utf8(number).unwrap_or_default()
}

/// The first input's title and its source (Node `persistSession`: `titleFromInput(sanitizeTitleSeed(input))`,
/// `first_input`; a blank input keeps [`PLACEHOLDER`], `default`). The one definition: the store's admission and user
/// message commit and the session actor's in-memory title all call it.
pub fn first_input(text: &str) -> (String, Source) {
    let shown = shown_input(text);
    if rust_cli_base::js::string::trim(&shown).is_empty() {
        return (PLACEHOLDER.to_owned(), Source::Default);
    }
    (from_input(&seed(&shown)), Source::FirstInput)
}

#[cfg(test)]
#[path = "title_tests.rs"]
mod tests;
