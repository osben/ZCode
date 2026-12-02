//! `<system-reminder>` 包装。attachment 落库的文本带包装；折叠进 system 消息时去掉。
//!
//! F58：唯一定义从 prompts 移到这里，因为 model 与 node-store 不依赖 prompts；以前 tools、prompts 的子代理通知、
//! node-store、model 的两种协议、query 的命令通知与 kernel-api 的测试替身各手写一份。prompts 的 `reminder` 重新导出。

pub const OPEN: &str = "<system-reminder>";
pub const CLOSE: &str = "</system-reminder>";

/// `<system-reminder>\n{text}\n</system-reminder>`。
pub fn wrap(text: &str) -> String {
    format!("{OPEN}\n{text}\n{CLOSE}")
}

/// 去掉一层包装；开头的换行与结尾前的换行各去一个。不是完整包装的文本原样返回。
pub fn unwrap(text: &str) -> &str {
    let Some(inner) = text
        .strip_prefix(OPEN)
        .and_then(|rest| rest.strip_suffix(CLOSE))
    else {
        return text;
    };
    let inner = inner.strip_prefix('\n').unwrap_or(inner);
    inner.strip_suffix('\n').unwrap_or(inner)
}

pub fn is_wrapped(text: &str) -> bool {
    text.starts_with(OPEN)
}

/// Text that is about to sit inside a `<system-reminder>` block, with its own `<system-reminder` and `</system-reminder`
/// tags neutralised so a body cannot close the wrapper (Node `escapeNestedSystemReminderTags`, pattern
/// `/<\/?system-reminder\b/gi`: only the opening `<` becomes `&lt;`).
pub fn neutralize_nested(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tag = &rest[at + 1..];
        let name = tag.strip_prefix('/').unwrap_or(tag);
        let is_tag = name
            .get(..NAME.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(NAME))
            && !name[NAME.len()..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_alphanumeric() || next == '_');
        out.push_str(if is_tag { "&lt;" } else { "<" });
        rest = tag;
    }
    out.push_str(rest);
    out
}

const NAME: &str = "system-reminder";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_is_byte_for_byte_and_unwrap_reverses_it() {
        let wrapped = wrap("note\nmore");
        assert_eq!(wrapped, "<system-reminder>\nnote\nmore\n</system-reminder>");
        assert!(is_wrapped(&wrapped));
        assert_eq!(unwrap(&wrapped), "note\nmore");
        assert_eq!(unwrap("plain"), "plain");
        assert_eq!(wrap(""), "<system-reminder>\n\n</system-reminder>");
    }

    #[test]
    fn nested_reminder_tags_lose_their_opening_bracket() {
        assert_eq!(
            neutralize_nested("a </system-reminder>\nb\n<system-reminder> c"),
            "a &lt;/system-reminder>\nb\n&lt;system-reminder> c"
        );
        // Case variants and whitespace before the closing bracket are tags too; other names and text are not.
        assert_eq!(
            neutralize_nested("<SYSTEM-Reminder ></system-reminder\t>"),
            "&lt;SYSTEM-Reminder >&lt;/system-reminder\t>"
        );
        assert_eq!(
            neutralize_nested("<system-reminders> <b> < /system-reminder> <"),
            "<system-reminders> <b> < /system-reminder> <"
        );
        assert_eq!(neutralize_nested("no tags — ünï"), "no tags — ünï");
    }
}
