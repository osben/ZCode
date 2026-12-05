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

/// JS `text.slice(0, units)` for the UTF-16 length of a string: the longest prefix of at most `units` UTF-16 code units that ends
/// on a character boundary (JS would keep half of a surrogate pair; a Rust string cannot).
pub(crate) fn slice_utf16(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &text[..at];
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_slices_end_on_a_character() {
        assert_eq!(slice_utf16("abc", 2), "ab");
        assert_eq!(slice_utf16("abc", 3), "abc");
        assert_eq!(slice_utf16("a\u{1F600}b", 2), "a");
        assert_eq!(slice_utf16("a\u{1F600}b", 3), "a\u{1F600}");
        assert_eq!(slice_utf16("\u{e9}z", 1), "\u{e9}");
    }

    #[test]
    fn js_whitespace_is_not_rusts() {
        assert_eq!(trim_js("\u{FEFF} a \u{A0}"), "a");
        assert_eq!(trim_js("\u{85}a\u{85}"), "\u{85}a\u{85}");
        assert_eq!(trim_start_js("\u{2028}\ta "), "a ");
    }
}
