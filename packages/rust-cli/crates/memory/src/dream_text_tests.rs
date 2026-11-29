use super::*;
use crate::dream_golden::{strings, text_golden};
use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::{AssistantMessage, ContentBlock};

#[test]
fn every_prompt_equals_nodes_output() {
    for case in text_golden()["prompts"].as_array().unwrap() {
        let built = build_dream_prompt(
            case["memoryRoot"].as_str().unwrap(),
            case["override"].as_str(),
            &strings(&case["sessionIds"]),
            case["transcriptRoot"].as_str().unwrap(),
        );
        assert_eq!(built, case["prompt"].as_str().unwrap(), "{}", case["name"]);
    }
}

#[test]
fn the_frozen_fixture_is_the_default_prompt() {
    // `dream-prompt.md` is the provider-visible fixture of Node's tests, with the values masked.
    let fixture = include_str!("../tests/golden/dream-prompt.md");
    let sessions = vec!["<SESSION_ID>".to_owned(); 7];
    let built = build_dream_prompt(
        "<MEMORY_ROOT>",
        None,
        &sessions,
        "<SESSION_TRANSCRIPT_ROOT>",
    );
    assert_eq!(built.trim_end(), fixture.trim_end());
}

#[test]
fn every_command_parses_as_node_does() {
    for case in text_golden()["commands"].as_array().unwrap() {
        let expected = match &case["result"] {
            Value::Null => None,
            result if result["ok"] == true => Some(DreamCommand::Run),
            _ => Some(DreamCommand::Usage),
        };
        let input = case["input"].as_str().unwrap();
        assert_eq!(parse_dream_command(input), expected, "{input:?}");
    }
}

#[test]
fn the_replies_are_nodes_texts() {
    let golden = text_golden();
    let replies = &golden["replies"];
    assert_eq!(usage_reply(), replies["usage"].as_str().unwrap());
    assert_eq!(started_reply(), replies["started"].as_str().unwrap());
    let skipped = &replies["skipped"];
    for (reason, key) in [
        (DreamSkip::Disabled, "memory-disabled"),
        (DreamSkip::Remote, "remote-workspace"),
        (DreamSkip::LockHeld, "lock-held"),
        (DreamSkip::NoFreshTranscripts, "no-fresh-transcripts"),
    ] {
        assert_eq!(skip_reply(reason), skipped[key].as_str().unwrap(), "{key}");
    }
}

#[test]
fn the_constants_are_nodes() {
    let golden = text_golden();
    assert_eq!(
        TASK_DESCRIPTION,
        golden["constants"]["taskDescription"].as_str().unwrap()
    );
    let suffix = golden["constants"]["requestSuffix"].as_str().unwrap();
    assert_eq!(request_label(0), format!("Model request 1{suffix}"));
    assert_eq!(request_label(49), format!("Model request 50{suffix}"));
}

fn outcome_of(raw: &Value) -> DreamOutcome {
    if raw["status"] == "consolidated" {
        return DreamOutcome::Consolidated {
            summary: raw["summary"].as_str().unwrap().to_owned(),
            touched_paths: strings(&raw["touchedPaths"]),
        };
    }
    // Node: an Error gives its message, a string itself, nothing gives the empty text.
    let message = match raw["error"]["kind"].as_str() {
        Some("error") => raw["error"]["message"].as_str().unwrap(),
        Some("string") => raw["error"]["value"].as_str().unwrap(),
        _ => "",
    };
    DreamOutcome::Failed {
        message: message.to_owned(),
    }
}

#[test]
fn every_notification_equals_nodes_output() {
    for case in text_golden()["notifications"].as_array().unwrap() {
        let outcome = outcome_of(&case["outcome"]);
        let name = case["name"].as_str().unwrap();
        if let Some(description) = case["description"].as_str() {
            let DreamOutcome::Consolidated { summary, .. } = &outcome else {
                panic!("{name}");
            };
            assert_eq!(completed_description(summary), description, "{name}");
        }
        assert_eq!(
            notification_title(&outcome),
            case["title"].as_str().unwrap(),
            "{name}"
        );
        assert_eq!(
            notification_text(&outcome),
            case["text"].as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn every_update_equals_nodes_output() {
    for case in text_golden()["updates"].as_array().unwrap() {
        let update = MemoryUpdate {
            paths: strings(&case["paths"]),
            in_context_paths: strings(&case["inContextPaths"]),
            summary: case["summary"].as_str().unwrap().to_owned(),
        };
        assert_eq!(update_summary(update.paths.len()), update.summary);
        assert_eq!(
            format_memory_update(&update),
            case["text"].as_str().unwrap(),
            "{:?}",
            case["paths"]
        );
    }
}

#[test]
fn every_activity_label_equals_nodes_output() {
    for case in text_golden()["activities"].as_array().unwrap() {
        assert_eq!(
            activity_label(case["name"].as_str().unwrap(), &case["input"]),
            case["label"].as_str().unwrap(),
            "{case}"
        );
    }
}

fn assistant(content: &Value) -> Message {
    let blocks = match content {
        Value::String(text) => vec![ContentBlock::Text { text: text.clone() }],
        Value::Array(items) => items
            .iter()
            .map(|item| serde_json::from_value(item.clone()).expect("a content block"))
            .collect(),
        _ => Vec::new(),
    };
    Message::Assistant(AssistantMessage {
        id: MessageId::new("m"),
        content: blocks,
        model: "m".to_owned(),
        stop_reason: None,
        usage: None,
    })
}

#[test]
fn the_final_text_equals_nodes_choice() {
    for case in text_golden()["finalTexts"].as_array().unwrap() {
        // The neutral entries: a message of a role, or an attachment (which has no role and is skipped).
        let entries: Vec<Message> = case["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| match entry["message"]["role"].as_str() {
                Some("assistant") => Some(assistant(&entry["message"]["content"])),
                _ => None,
            })
            .collect();
        assert_eq!(
            final_assistant_text(&entries).as_deref(),
            case["result"].as_str(),
            "{}",
            case["name"]
        );
    }
}
