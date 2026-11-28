//! Fork: a compact summary whose streaming leg fails before any content block finished is sent once more without
//! streaming (Node `runCompactSummaryModelRequest` / `handleCompactSummaryStreamFailure`, E2E
//! `conversation-session-compact-stream-fallback`).
use std::sync::Arc;

use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::message::{ContentBlock, Usage};
use rust_cli_kernel_api::model::{ModelError, ModelEvent, QuerySource};
use rust_cli_kernel_api::orchestration::QueryStop;
use rust_cli_kernel_api::testing::{ScriptedModel, text_response};

use crate::run::tests::{parts, request, scope};

async fn run(model: Arc<ScriptedModel>, source: QuerySource) -> Result<QueryStop, String> {
    let mut request = request("summarize");
    request.source = source;
    let (scope, _sink) = scope(parts(model, Vec::new()), &request, Abort::new());
    crate::run::run(scope, request)
        .await
        .map_err(|error| error.to_string())
}

fn invalid() -> Vec<Result<ModelEvent, ModelError>> {
    vec![Err(ModelError::InvalidRequest {
        message: "Streaming is not supported".to_owned(),
    })]
}

#[tokio::test]
async fn a_failed_stream_leg_is_sent_again_without_streaming() {
    let model = Arc::new(ScriptedModel::new(vec![
        invalid(),
        text_response(&["summary"]),
    ]));
    let stop = run(model.clone(), QuerySource::Compact).await;
    assert_eq!(stop, Ok(QueryStop::Completed));
    let sent = model.requests();
    assert_eq!(sent.len(), 2);
    assert!(!sent[0].options.non_streaming);
    assert!(sent[1].options.non_streaming);
}

#[tokio::test]
async fn the_fallback_is_tried_once() {
    let model = Arc::new(ScriptedModel::new(vec![invalid(), invalid()]));
    let stop = run(model.clone(), QuerySource::Compact).await;
    assert!(stop.is_err());
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn a_failure_after_a_finished_block_is_not_replayed() {
    let model = Arc::new(ScriptedModel::new(vec![
        vec![
            Ok(ModelEvent::MessageStart {
                id: "msg".to_owned(),
                model: "scripted".to_owned(),
                usage: Usage::default(),
            }),
            Ok(ModelEvent::BlockStart {
                index: 0,
                block: ContentBlock::Text {
                    text: String::new(),
                },
            }),
            Ok(ModelEvent::BlockStop { index: 0 }),
            Err(ModelError::Network {
                message: "reset".to_owned(),
            }),
        ],
        text_response(&["unused"]),
    ]));
    let _ = run(model.clone(), QuerySource::Compact).await;
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn prompt_too_long_is_left_to_the_compaction_ladder() {
    let model = Arc::new(ScriptedModel::new(vec![
        vec![Err(ModelError::PromptTooLong {
            message: "too long".to_owned(),
        })],
        text_response(&["unused"]),
    ]));
    let _ = run(model.clone(), QuerySource::Compact).await;
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_main_request_is_never_replayed_without_streaming() {
    let model = Arc::new(ScriptedModel::new(vec![
        invalid(),
        text_response(&["unused"]),
    ]));
    let stop = run(model.clone(), QuerySource::MainThread).await;
    assert!(stop.is_err());
    assert_eq!(model.requests().len(), 1);
}
