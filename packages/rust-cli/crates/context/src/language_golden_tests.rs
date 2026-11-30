//! Node's reply language scenarios replayed through the assembler (specs/fork-rust-reply-language.md, acceptance case 2),
//! against `tests/golden/reply-language.json` written by `scripts/rust-cli/reply-language-goldens.ts`.

use rust_cli_kernel_api::compaction::PostCompactContext;
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::model::QuerySource;
use rust_cli_kernel_api::orchestration::ContextBuilder;
use serde_json::Value;

use crate::language_tests::{
    Scripted, assembler, boundary_keeping, human, language_attachment_with, language_texts,
    request, visible,
};

fn golden() -> Value {
    serde_json::from_str(include_str!("../tests/golden/reply-language.json")).unwrap()
}

fn texts(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|text| text.as_str().unwrap().to_owned())
        .collect()
}

/// The main thread flows: the task types Node treats as `main_turn`.
fn is_main(task_type: &str) -> bool {
    !matches!(
        task_type,
        "subagent_child" | "workflow_child" | "nested_workflow_child"
    )
}

#[tokio::test]
async fn every_main_thread_flow_announces_and_restates_what_node_does() {
    let golden = golden();
    let flows = golden["flows"].as_array().unwrap();
    assert!(flows.len() >= 15);
    let mut replayed = 0;
    for flow in flows {
        let name = flow["name"].as_str().unwrap();
        let task_type = flow["taskType"].as_str().unwrap();
        if !is_main(task_type) {
            continue;
        }
        let source = Scripted::new();
        let context = assembler(Some(source.clone()), None);
        let mut history: Vec<Message> = vec![human()];
        for (index, step) in flow["steps"].as_array().unwrap().iter().enumerate() {
            let at = format!("{name}, step {index}");
            if let Some(compact) = step.get("compact") {
                // The real layout: the kept tail is part of the log before the compaction and stays there, the boundary
                // names it, and what is restated follows the boundary. The model sees the active history, which is
                // Node's `[...kept, ...restated]`.
                let kept_id = format!("kept-{index}");
                let kept: Vec<Message> = match compact["keptLanguage"].as_str() {
                    Some(language) => vec![language_attachment_with(
                        &kept_id,
                        &rust_cli_kernel_api::reply_language::body(language),
                    )],
                    None => Vec::new(),
                };
                history.extend(kept.iter().cloned());
                let restated: Vec<Message> = context
                    .post_compact_with_history(request(QuerySource::MainThread), &history, &kept)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|a| a.source == rust_cli_kernel_api::reply_language::SOURCE)
                    .map(Message::Attachment)
                    .collect();
                assert_eq!(language_texts(&restated), texts(&step["restated"]), "{at}");
                history.push(boundary_keeping(
                    (!kept.is_empty()).then_some((kept_id.as_str(), kept_id.as_str())),
                ));
                history.extend(restated);
            } else {
                match &step["read"] {
                    Value::String(word) if word == "unset" => source.answer(Ok(None)),
                    Value::String(word) if word == "failed" => {
                        source.answer(Err("did not reply in time".to_owned()));
                    }
                    Value::Object(set) => {
                        source.answer(Ok(Some(set["set"].as_str().unwrap().to_owned())));
                    }
                    other => panic!("unknown read {other}"),
                }
                let found: Vec<Message> = context
                    .turn_attachments(request(QuerySource::MainThread), &history)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(Message::Attachment)
                    .collect();
                assert_eq!(language_texts(&found), texts(&step["announced"]), "{at}");
                history.extend(found);
            }
            assert_eq!(
                language_texts(&visible(&history)),
                texts(&step["history"]),
                "{at}: what the model sees after the step"
            );
        }
        replayed += 1;
    }
    assert!(replayed >= 14, "only {replayed} flows were replayed");
}

#[tokio::test]
async fn the_children_node_excludes_get_nothing_whatever_the_host_says() {
    let golden = golden();
    let mut checked = 0;
    for flow in golden["flows"].as_array().unwrap() {
        let task_type = flow["taskType"].as_str().unwrap();
        if is_main(task_type) {
            continue;
        }
        // Node announces nothing for the task type; zcode-rs runs these as `Subagent` requests that never read.
        for step in flow["steps"].as_array().unwrap() {
            assert_eq!(step["announced"], serde_json::json!([]), "{task_type}");
        }
        let source = Scripted::new();
        source.answer(Ok(Some("English".to_owned())));
        let context = assembler(Some(source.clone()), None);
        let found = context
            .turn_attachments(
                request(QuerySource::Subagent(task_type.to_owned())),
                &[human()],
            )
            .await
            .unwrap();
        assert!(
            found
                .iter()
                .all(|a| a.source != rust_cli_kernel_api::reply_language::SOURCE)
        );
        assert_eq!(source.asks(), 0);
        checked += 1;
    }
    assert_eq!(checked, 3);
}
