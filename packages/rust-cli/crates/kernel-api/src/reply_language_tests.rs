//! The reply language texts against Node's own output (`crates/context/tests/golden/reply-language.json`, written by
//! `scripts/rust-cli/reply-language-goldens.ts`; specs/fork-rust-reply-language.md, acceptance cases 1 and 4).

use serde_json::Value;

use super::*;
use crate::ids::MessageId;
use crate::message::{AttachmentMessage, CompactBoundary, CompactTrigger, SystemMessage};

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../context/tests/golden/reply-language.json"
    ))
    .unwrap()
}

fn attachment(source: &str, body: &str) -> Message {
    Message::Attachment(AttachmentMessage {
        id: MessageId::new("msg_1"),
        source: source.to_owned(),
        text: rust_cli_base::reminder::wrap(body),
        data: Value::Null,
    })
}

fn boundary() -> Message {
    Message::System(SystemMessage::CompactBoundary(CompactBoundary {
        id: MessageId::new("msg_b"),
        trigger: CompactTrigger::Manual,
        pre_tokens: 0,
        summary: MessageId::new("msg_s"),
        preserved: None,
        discovered_tools: Vec::new(),
    }))
}

#[test]
fn the_clear_text_is_nodes() {
    assert_eq!(CLEARED, golden()["cleared"].as_str().unwrap());
}

#[test]
fn every_body_is_what_node_builds_and_reads_back() {
    let golden = golden();
    let cases = golden["bodies"].as_array().unwrap();
    assert!(cases.len() >= 10);
    for case in cases {
        let input = case["input"].as_str().unwrap();
        let expected = case["body"].as_str().unwrap();
        assert_eq!(body(input), expected, "the body of {input:?}");
        assert_eq!(
            of_body(expected).as_deref(),
            case["language"].as_str(),
            "the language read back from the body of {input:?}"
        );
    }
}

#[test]
fn a_text_that_is_not_a_body_gives_no_language() {
    for case in golden()["tampered"].as_array().unwrap() {
        let text = case["body"].as_str().unwrap();
        assert_eq!(of_body(text), None, "{text:?}");
    }
}

#[test]
fn the_ampersand_is_escaped_first_and_quotes_stay() {
    assert!(body("a & <b> \"c\"").contains("Always respond in a &amp; &lt;b&gt; \"c\"."));
    assert!(body("&lt;").contains("Always respond in &amp;lt;."));
    assert!(body("x\u{2028}y\u{85}z").contains("x&#8232;y&#133;z"));
}

#[test]
fn the_title_language_is_the_latest_announcement_unless_it_was_cleared() {
    let golden = golden();
    for case in golden["titles"].as_array().unwrap() {
        let history: Vec<Message> = case["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|content| attachment(SOURCE, content.as_str().unwrap()))
            .collect();
        assert_eq!(
            latest(&history).as_deref(),
            case["latest"].as_str(),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn only_the_history_after_the_last_boundary_counts() {
    let language = attachment(SOURCE, &body("日本語"));
    let other = attachment("model", "not a language");
    assert_eq!(
        latest(&[language.clone(), boundary(), other.clone()]),
        None,
        "a language before the boundary is not in the history Node sees"
    );
    assert_eq!(
        latest(&[boundary(), language, other]).as_deref(),
        Some("日本語")
    );
}

#[test]
fn a_record_written_by_node_reads_the_same() {
    // Node stores the wrapped text and no data; so does the attachment built here.
    let node_written = attachment(SOURCE, &body("Русский"));
    assert_eq!(latest(&[node_written]).as_deref(), Some("Русский"));
}
