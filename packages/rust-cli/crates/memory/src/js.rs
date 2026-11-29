//! JavaScript string rules that Node's memory code relies on and Rust's std differs in.

/// JS `WhiteSpace` and `LineTerminator`: Unicode White_Space plus U+FEFF, without U+0085 (Rust's `trim` strips U+0085 and
/// keeps U+FEFF, the opposite).
pub(crate) fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

/// JS `String.prototype.trim`.
pub(crate) fn trim_js(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// JS `String.prototype.trimStart`.
pub(crate) fn trim_start_js(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_whitespace_is_not_rusts() {
        assert_eq!(trim_js("\u{FEFF} a \u{A0}"), "a");
        assert_eq!(trim_js("\u{85}a\u{85}"), "\u{85}a\u{85}");
        assert_eq!(trim_start_js("\u{2028}\ta "), "a ");
    }
}
