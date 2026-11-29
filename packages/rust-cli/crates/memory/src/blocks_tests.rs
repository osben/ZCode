//! The block lexer port: it compiles and splits the shapes a MEMORY.md has. The agreement with marked on generated input is
//! `index_tests` (the corpus).

use super::{Kind, lex, lex_windowed, rules};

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

/// The windows in front of the whole-text match change nothing: large documents made of the corpus' block shapes lex to the
/// same tokens with and without them.
#[test]
fn the_windows_do_not_change_the_tokens_of_large_documents() {
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("../tests/golden/index-corpus.json")).unwrap();
    let inputs: Vec<&str> = corpus["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["input"].as_str().unwrap())
        .collect();
    let mut documents: Vec<String> = inputs.chunks(120).map(|chunk| chunk.join("\n\n")).collect();
    documents.push(inputs.join("\n"));
    documents.push(
        inputs
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n"),
    );
    assert!(documents.iter().any(|document| document.len() > 70_000));
    for (index, document) in documents.iter().enumerate() {
        let windowed = lex_windowed(document, true).unwrap();
        let plain = lex_windowed(document, false).unwrap();
        assert_eq!(windowed.len(), plain.len(), "document {index}");
        for (position, (left, right)) in windowed.iter().zip(&plain).enumerate() {
            assert_eq!(left.kind, right.kind, "document {index} token {position}");
            assert_eq!(left.raw, right.raw, "document {index} token {position}");
        }
    }
}
