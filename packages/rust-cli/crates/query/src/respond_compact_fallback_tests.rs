//! Fork: a compact summary whose streaming leg fails before any content block finished is sent once more without
//! streaming (Node `runCompactSummaryModelRequest` / `handleCompactSummaryStreamFailure`, E2E
//! `conversation-session-compact-stream-fallback`). Node rethrows a setup failure instead: an HTTP rejection before the
//! body started (404 excepted) and a local setup error (`isCompactSummarySetupFailure`).
use std::sync::Arc;

use futures_util::stream::BoxStream;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::failure_probe::FailurePhase;
use rust_cli_kernel_api::message::{ContentBlock, Usage};
use rust_cli_kernel_api::model::{ModelError, ModelEvent, ModelPort, ModelRequest, QuerySource};
use rust_cli_kernel_api::orchestration::QueryStop;
use rust_cli_kernel_api::testing::{ScriptedModel, text_response};
use tokio_util::sync::CancellationToken;

use crate::run::tests::{parts, request, scope};

/// Stands in for the transport: writes the phase of the failed attempt into the request's probe.
struct Phased {
    inner: Arc<ScriptedModel>,
    phase: FailurePhase,
}

impl ModelPort for Phased {
    fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        if let Some(probe) = &request.options.failure_probe {
            probe.set(self.phase);
        }
        self.inner.stream(request, cancel)
    }
}

async fn run_phased(
    model: Arc<ScriptedModel>,
    phase: FailurePhase,
    source: QuerySource,
) -> Result<QueryStop, String> {
    let mut request = request("summarize");
    request.source = source;
    let port: Arc<dyn ModelPort> = Arc::new(Phased {
        inner: model,
        phase,
    });
    let (scope, _sink) = scope(parts(port, Vec::new()), &request, Abort::new());
    crate::run::run(scope, request)
        .await
        .map_err(|error| error.to_string())
}

async fn run(model: Arc<ScriptedModel>, source: QuerySource) -> Result<QueryStop, String> {
    run_phased(model, FailurePhase::Unknown, source).await
}

fn network() -> Vec<Result<ModelEvent, ModelError>> {
    vec![Err(ModelError::Network {
        message: "reset".to_owned(),
    })]
}

fn rejected(status: u16) -> Vec<Result<ModelEvent, ModelError>> {
    vec![Err(ModelError::Server {
        status,
        message: "rejected".to_owned(),
    })]
}

#[tokio::test]
async fn a_failed_stream_leg_is_sent_again_without_streaming() {
    let model = Arc::new(ScriptedModel::new(vec![
        network(),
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
async fn a_404_before_the_body_is_replayed() {
    // The E2E fixture answers the streaming leg with a 404 invalid_request_error.
    let model = Arc::new(ScriptedModel::new(vec![
        vec![Err(ModelError::InvalidRequest {
            message: "Streaming is not supported".to_owned(),
        })],
        text_response(&["summary"]),
    ]));
    let stop = run_phased(
        model.clone(),
        FailurePhase::Setup { status: 404 },
        QuerySource::Compact,
    )
    .await;
    assert_eq!(stop, Ok(QueryStop::Completed));
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn an_http_rejection_before_the_body_is_not_replayed() {
    for status in [400_u16, 401, 403, 429, 500, 529] {
        let model = Arc::new(ScriptedModel::new(vec![
            rejected(status),
            text_response(&["unused"]),
        ]));
        let stop = run_phased(
            model.clone(),
            FailurePhase::Setup { status },
            QuerySource::Compact,
        )
        .await;
        assert!(stop.is_err(), "{status}");
        assert_eq!(model.requests().len(), 1, "{status}");
    }
}

#[tokio::test]
async fn a_failure_after_the_body_started_is_replayed_whatever_its_class() {
    for error in [
        ModelError::Overloaded {
            message: "busy".to_owned(),
        },
        ModelError::RateLimited {
            message: "slow".to_owned(),
            retry_after_ms: None,
        },
    ] {
        let model = Arc::new(ScriptedModel::new(vec![
            vec![Err(error)],
            text_response(&["summary"]),
        ]));
        let stop = run_phased(model.clone(), FailurePhase::Body, QuerySource::Compact).await;
        assert_eq!(stop, Ok(QueryStop::Completed));
        assert_eq!(model.requests().len(), 2);
    }
}

#[tokio::test]
async fn a_local_setup_error_is_not_replayed() {
    for error in [
        ModelError::InvalidRequest {
            message: "encoding the messages".to_owned(),
        },
        ModelError::Unsupported {
            what: "server tools on this protocol".to_owned(),
        },
    ] {
        let model = Arc::new(ScriptedModel::new(vec![
            vec![Err(error)],
            text_response(&["unused"]),
        ]));
        let stop = run(model.clone(), QuerySource::Compact).await;
        assert!(stop.is_err());
        assert_eq!(model.requests().len(), 1);
    }
}

#[tokio::test]
async fn a_missing_credential_is_replayed_like_node() {
    // Node `ModelRequestAuthMissing` is not one of the compact setup codes.
    let model = Arc::new(ScriptedModel::new(vec![
        vec![Err(ModelError::Authentication {
            message: "no credential".to_owned(),
        })],
        text_response(&["summary"]),
    ]));
    let stop = run(model.clone(), QuerySource::Compact).await;
    assert_eq!(stop, Ok(QueryStop::Completed));
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn a_failure_before_the_request_was_sent_is_not_replayed() {
    let model = Arc::new(ScriptedModel::new(vec![
        network(),
        text_response(&["unused"]),
    ]));
    let stop = run_phased(
        model.clone(),
        FailurePhase::SetupNoStatus,
        QuerySource::Compact,
    )
    .await;
    assert!(stop.is_err());
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn the_fallback_is_tried_once() {
    let model = Arc::new(ScriptedModel::new(vec![network(), network()]));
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
    let _ = run_phased(model.clone(), FailurePhase::Body, QuerySource::Compact).await;
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_main_request_is_never_replayed_without_streaming() {
    let model = Arc::new(ScriptedModel::new(vec![
        network(),
        text_response(&["unused"]),
    ]));
    let stop = run(model.clone(), QuerySource::MainThread).await;
    assert!(stop.is_err());
    assert_eq!(model.requests().len(), 1);
}

struct Ticket;

#[async_trait::async_trait]
impl rust_cli_kernel_api::off_peak_ticket::OffPeakTicketSource for Ticket {
    async fn acquire(&self) -> Result<rust_cli_kernel_api::off_peak_ticket::Ticket, ModelError> {
        unreachable!("the scripted model sends nothing")
    }

    fn refused_as_expired(&self, _provider: &str, _error: &ModelError) -> bool {
        false
    }

    async fn expired(&self, _ticket_id: &str) -> Result<(), ModelError> {
        Ok(())
    }
}

/// Fork (slice 3 layer B): the off-peak turn's ticket rides on both legs of the compact summary, the streaming one and
/// the replay without streaming.
#[tokio::test]
async fn both_legs_of_a_compact_summary_carry_the_turns_off_peak_ticket() {
    let model = Arc::new(ScriptedModel::new(vec![
        network(),
        text_response(&["summary"]),
    ]));
    let mut request = request("summarize");
    request.source = QuerySource::Compact;
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    let mut scope = crate::RunScope::new(
        &request,
        sink,
        parts(model.clone(), Vec::new()),
        Abort::new(),
    );
    scope.off_peak_ticket = Some(rust_cli_kernel_api::off_peak_ticket::TicketSource(
        Arc::new(Ticket),
    ));
    let stop = crate::run::run(Arc::new(scope), request).await.unwrap();
    assert_eq!(stop, QueryStop::Completed);
    let sent = model.requests();
    assert_eq!(sent.len(), 2);
    assert!(!sent[0].options.non_streaming && sent[1].options.non_streaming);
    assert!(
        sent.iter()
            .all(|sent| sent.options.off_peak_ticket.is_some())
    );
}
