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

/// The comment fast path is the html pattern: on every line start of the corpus and of some edge texts it matches the same
/// length as the regex.
#[test]
fn the_comment_fast_path_matches_the_html_pattern() {
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("../tests/golden/index-corpus.json")).unwrap();
    let mut texts: Vec<String> = corpus["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["input"].as_str().unwrap().replace("\r\n", "\n"))
        .collect();
    for edge in [
        "<!-->",
        "<!--->",
        "<!---->",
        "<!-- a -->",
        "<!-- a",
        "<!--",
        " <!-- a --> tail\n\nx",
        "   <!-- a -->\n\n\nx",
        "    <!-- a -->",
        "<!-- a -->>",
        "<!-- a --\n-->\n",
        "<!--->x\n",
        "<!-->\n\n",
        "<!-- a -->\r\nb",
    ] {
        texts.push(edge.to_owned());
    }
    let mut compared = 0;
    for text in &texts {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        for start in starts {
            let tail = &text[start..];
            if let Some(fast) = super::comment_block_for_tests(tail) {
                assert_eq!(Some(fast), super::html_regex_for_tests(tail), "{tail:?}");
                compared += 1;
            }
        }
    }
    assert!(
        compared > 300,
        "only {compared} comment starts were compared"
    );
}
