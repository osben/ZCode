//! The block lexer port: it compiles and splits the shapes a MEMORY.md has. The agreement with marked on generated input is
//! `index_tests` (the corpus).

use super::{Kind, lex, rules};

#[test]
fn every_regex_compiles() {
    assert!(rules().is_some());
}

#[test]
fn the_tokens_of_an_index_keep_every_byte() {
    let text = "# Index\n\n- [A](a.md) - hook\n- [B](b.md) - hook\n\n<!-- note -->\n\ntext\n";
    let tokens = lex(text).unwrap();
    let joined: String = tokens.iter().map(|token| token.raw.as_str()).collect();
    assert_eq!(joined, text);
    let kinds: Vec<Kind> = tokens.iter().map(|token| token.kind).collect();
    assert!(kinds.contains(&Kind::List));
    assert!(kinds.contains(&Kind::Html));
}

#[test]
fn a_comment_inside_a_list_item_is_not_an_html_token() {
    let tokens = lex("- item\n  <!-- inside -->\n- next\n").unwrap();
    assert!(tokens.iter().all(|token| token.kind != Kind::Html));
}

#[test]
fn a_repeated_link_definition_loses_its_raw_text() {
    let tokens = lex("[ref]: http://x.test\n\n[ref]: http://y.test\n\nend\n").unwrap();
    let joined: String = tokens.iter().map(|token| token.raw.as_str()).collect();
    assert!(!joined.contains("y.test"));
}
