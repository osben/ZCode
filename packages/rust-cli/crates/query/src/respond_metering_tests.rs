//! 模型请求与工具调用的计时（docs/specs/rust-cli/usage.md §1、§2）：计时点、状态、与消息同批提交。
use std::sync::Arc;

use futures_util::stream::{self, BoxStream, StreamExt};
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::message::{Message, StopReason};
use rust_cli_kernel_api::metering::{CallStatus, Metered, ModelCall, ToolCall};
use rust_cli_kernel_api::model::{
    ModelError, ModelEvent, ModelNotice, ModelPort, ModelRequest, ModelStreamItem, QuerySource,
};
use rust_cli_kernel_api::testing::{
    FakeTool, RecordingSink, ScriptedModel, StepClock, selection, text_response, tool_use_response,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::run::tests::{parts, request, scope};

async fn run(
    model: Arc<dyn ModelPort>,
    tools: Vec<Arc<dyn rust_cli_kernel_api::tool::Tool>>,
) -> (
    Result<
        rust_cli_kernel_api::orchestration::QueryStop,
        rust_cli_kernel_api::orchestration::QueryError,
    >,
    Arc<RecordingSink>,
) {
    let mut parts = parts(model, tools);
    // 每读一次前进 10 ms：计时点的先后可以逐个核对。
    parts.clock = Arc::new(StepClock::new(10, 10));
    let request = request("hi");
    let (scope, sink) = scope(parts, &request, Abort::new());
    (crate::run::run(scope, request).await, sink)
}

fn models(sink: &RecordingSink) -> Vec<(Option<String>, ModelCall)> {
    sink.metered()
        .into_iter()
        .filter_map(|(message, metered)| match metered {
            Metered::Model(call) => Some((message.map(|id| id.as_str().to_owned()), call)),
            Metered::Tool(_) => None,
        })
        .collect()
}

fn tools(sink: &RecordingSink) -> Vec<(Option<String>, ToolCall)> {
    sink.metered()
        .into_iter()
        .filter_map(|(message, metered)| match metered {
            Metered::Tool(call) => Some((message.map(|id| id.as_str().to_owned()), call)),
            Metered::Model(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn a_text_reply_is_timed_and_committed_with_its_assistant_message() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["", "hel", "lo"])]));
    let (stop, sink) = run(model, Vec::new()).await;
    stop.unwrap();
    let calls = models(&sink);
    assert_eq!(calls.len(), 1);
    let (message, call) = &calls[0];
    let assistant = sink
        .messages()
        .into_iter()
        .find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        })
        .unwrap();
    assert_eq!(message.as_deref(), Some(assistant.id.as_str()));
    assert_eq!(call.message, assistant.id);
    assert_eq!(call.source, QuerySource::MainThread);
    assert_eq!(call.selection, selection());
    // 请求前、第一个非空的文本增量（空串不算）、流结束各读一次时钟。首个内容与首字是同一个增量、同一次读时钟
    // （修复线 F105）。
    assert_eq!(
        (
            call.started_at_ms,
            call.first_token_at_ms,
            call.first_content_at_ms,
            call.completed_at_ms
        ),
        (10, Some(20), Some(20), 30)
    );
    assert_eq!(call.status, CallStatus::Completed);
    assert_eq!(call.stop_reason, Some(StopReason::EndTurn));
    assert_eq!((call.tool_calls, call.retries), (0, 0));
    assert!(call.error.is_none());
}

/// Fork (specs/fork-rust-context-breakdown.md rule 3): the main request's call carries the coarse breakdown of the
/// request it answered, for the App's context usage.
#[tokio::test]
async fn a_main_request_carries_the_breakdown_of_what_it_sent() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["hello"])]));
    let (stop, sink) = run(model, Vec::new()).await;
    stop.unwrap();
    let calls = models(&sink);
    let breakdown = &calls[0].1.context_breakdown;
    assert!(!breakdown.is_empty());
    assert!(breakdown.iter().all(|item| item.chars > 0));
    // The user message "hi" is part of the request.
    assert!(breakdown.iter().any(|item| item.source == "messages"));
}

#[tokio::test]
async fn a_tool_round_commits_the_tool_call_with_its_result() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Echo", &json!({})),
        text_response(&["done"]),
    ]));
    let tool: Arc<dyn rust_cli_kernel_api::tool::Tool> =
        Arc::new(FakeTool::new("Echo", true, "héllo"));
    let (stop, sink) = run(model, vec![tool]).await;
    stop.unwrap();
    let calls = models(&sink);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1.tool_calls, 1);
    assert_eq!(calls[0].1.stop_reason, Some(StopReason::ToolUse));
    let tool_calls = tools(&sink);
    assert_eq!(tool_calls.len(), 1);
    let (message, call) = &tool_calls[0];
    let result = sink
        .messages()
        .into_iter()
        .find(|m| matches!(m, Message::User(u) if matches!(u.origin, rust_cli_kernel_api::message::UserOrigin::ToolResult { .. })))
        .unwrap();
    assert_eq!(message.as_deref(), Some(result.id().as_str()));
    assert_eq!(call.tool_use.as_str(), "toolu_1");
    assert_eq!(call.name, "Echo");
    assert_eq!(call.status, CallStatus::Completed);
    // `héllo` 是 6 个 UTF-8 字节。
    assert_eq!(call.output_bytes, 6);
    assert!(call.started_at_ms <= call.completed_at_ms);
    assert!(calls[0].1.started_at_ms < call.started_at_ms);
}

/// 修复线 F105（tui-display.md §2.6）：只有工具调用的响应没有首字（用量表那一列照旧为空），但有首个内容：tool_use 块
/// 开始那一刻。旧代码没有这个时刻，footer 因此没有 TPS。
#[tokio::test]
async fn a_tool_only_reply_has_a_first_content_time() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Echo", &json!({"text": "hi"})),
        text_response(&["done"]),
    ]));
    let tool: Arc<dyn rust_cli_kernel_api::tool::Tool> =
        Arc::new(FakeTool::new("Echo", true, "ok"));
    let (stop, sink) = run(model, vec![tool]).await;
    stop.unwrap();
    let calls = models(&sink);
    let call = &calls[0].1;
    assert_eq!(call.first_token_at_ms, None);
    // 请求前读一次（10），块开始读一次（20）；参数增量不再读。
    assert_eq!(
        (call.started_at_ms, call.first_content_at_ms),
        (10, Some(20))
    );
    assert!(call.completed_at_ms > 20);
    // 文字回复的请求两者相同。
    let text = &calls[1].1;
    assert!(text.first_token_at_ms.is_some());
    assert_eq!(text.first_content_at_ms, text.first_token_at_ms);
}

/// 推理在前、文字在后：首个内容与首字都是推理的第一个非空增量；工具参数增量先到时只有首个内容。
#[test]
fn the_first_content_is_text_reasoning_or_tool_input() {
    use rust_cli_kernel_api::message::ContentBlock;
    use rust_cli_kernel_api::model::BlockDelta;

    use crate::respond::content_starts;

    let delta = |delta| ModelEvent::BlockDelta { index: 0, delta };
    assert!(content_starts(&delta(BlockDelta::Text("a".into()))));
    assert!(content_starts(&delta(BlockDelta::Thinking("b".into()))));
    assert!(content_starts(&delta(BlockDelta::InputJson("{".into()))));
    assert!(!content_starts(&delta(BlockDelta::Text(String::new()))));
    assert!(!content_starts(&delta(BlockDelta::Signature("s".into()))));
    assert!(!content_starts(&delta(
        BlockDelta::InputJson(String::new())
    )));
    let block = |block| ModelEvent::BlockStart { index: 0, block };
    let tool = |input| ContentBlock::ToolUse {
        id: rust_cli_kernel_api::ids::ToolUseId::new("toolu_1"),
        name: "Echo".into(),
        input,
    };
    // Node counts a tool call at its first non-empty argument, or a start that already holds an input object.
    assert!(!content_starts(&block(tool(json!({})))));
    assert!(content_starts(&block(tool(json!({"a": 1})))));
    assert!(content_starts(&block(ContentBlock::ServerToolUse {
        id: "srvtoolu_1".into(),
        name: "web_search".into(),
        input: json!({"query": "q"}),
    })));
    assert!(content_starts(&block(ContentBlock::Text {
        text: "a".into()
    })));
    assert!(content_starts(&block(ContentBlock::Thinking {
        thinking: "b".into(),
        signature: None,
        openai: None,
    })));
    assert!(!content_starts(&block(ContentBlock::Text {
        text: String::new()
    })));
    assert!(!content_starts(&ModelEvent::MessageStop));
}

#[tokio::test]
async fn an_unknown_tool_is_timed_as_an_error_without_running() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response("toolu_1", "Missing", &json!({})),
        text_response(&["done"]),
    ]));
    let (stop, sink) = run(model, Vec::new()).await;
    stop.unwrap();
    let tool_calls = tools(&sink);
    assert_eq!(tool_calls.len(), 1);
    let call = &tool_calls[0].1;
    assert_eq!(call.status, CallStatus::Error);
    assert_eq!(call.started_at_ms, call.completed_at_ms);
}

#[tokio::test]
async fn a_failed_request_without_content_is_committed_alone() {
    let model = Arc::new(ScriptedModel::new(vec![vec![Err(
        ModelError::InvalidRequest {
            message: "bad".to_owned(),
        },
    )]]));
    let (stop, sink) = run(model, Vec::new()).await;
    assert!(stop.is_err());
    let calls = models(&sink);
    assert_eq!(calls.len(), 1);
    let (message, call) = &calls[0];
    assert_eq!(message, &None);
    assert_eq!(call.status, CallStatus::Error);
    assert_eq!(
        call.error,
        Some(ModelError::InvalidRequest {
            message: "bad".to_owned()
        })
    );
    assert_eq!(call.first_token_at_ms, None);
}

/// 先发两次重试通知、再给文本响应的模型（适配器内部的重试算在同一次调用里）。
struct RetryingModel;

impl ModelPort for RetryingModel {
    fn stream(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        stream::iter(text_response(&["ok"])).boxed()
    }

    fn stream_with_notices(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelStreamItem, ModelError>> {
        let retry = || {
            Ok(ModelStreamItem::Notice(ModelNotice::Retrying {
                attempt: 1,
                max_retries: 10,
                delay_ms: 0,
                error: ModelError::Overloaded {
                    message: "busy".to_owned(),
                },
            }))
        };
        let events = text_response(&["ok"])
            .into_iter()
            .map(|event| event.map(ModelStreamItem::Event));
        stream::iter([retry(), retry()].into_iter().chain(events)).boxed()
    }
}

#[tokio::test]
async fn adapter_retries_are_counted_in_the_same_call() {
    let (stop, sink) = run(Arc::new(RetryingModel), Vec::new()).await;
    stop.unwrap();
    let calls = models(&sink);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1.retries, 2);
    assert_eq!(calls[0].1.status, CallStatus::Completed);
}

/// A model port whose transport noticed the first content frame when it arrived (before the events were released).
struct Noticing(ScriptedModel, Vec<ModelNotice>);

impl ModelPort for Noticing {
    fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        self.0.stream(request, cancel)
    }

    fn stream_with_notices(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> BoxStream<'static, Result<ModelStreamItem, ModelError>> {
        let notice = stream::iter(
            self.1
                .clone()
                .into_iter()
                .map(|notice| Ok(ModelStreamItem::Notice(notice))),
        );
        notice
            .chain(
                self.0
                    .stream(request, cancel)
                    .map(|item| item.map(ModelStreamItem::Event)),
            )
            .boxed()
    }
}

/// Fork (specs/fork-rust-session-debug.md): the first content is the clock at the transport's notice, the moment the
/// frame arrived, read once; the held events that follow do not read it again, and the notice is not shown to the UI.
/// (The transport's own timing of the notice is tested in `model/src/transport/read_tests.rs`.)
#[tokio::test]
async fn the_first_content_is_stamped_at_the_transports_notice() {
    let model = Arc::new(Noticing(
        ScriptedModel::new(vec![
            tool_use_response("toolu_1", "Echo", &json!({"text": "hi"})),
            text_response(&["done"]),
        ]),
        vec![ModelNotice::FirstContent],
    ));
    let tool: Arc<dyn rust_cli_kernel_api::tool::Tool> =
        Arc::new(FakeTool::new("Echo", true, "ok"));
    let (stop, sink) = run(model, vec![tool]).await;
    stop.unwrap();
    let calls = models(&sink);
    // Read once before the request (10), once at the notice (20): the events after it read nothing for the stamp.
    assert_eq!(
        (calls[0].1.started_at_ms, calls[0].1.first_content_at_ms),
        (10, Some(20))
    );
    assert!(
        !sink
            .events()
            .iter()
            .any(|event| format!("{event:?}").contains("FirstContent"))
    );
}

/// Fork (review round 2): the stamp belongs to the attempt that produced the response. Attempt 1 decoded a tool start
/// (its notice read the clock) and then failed; the resent attempt 2 notices its own first content later. Node re-resolves
/// the timing per attempt, so the later notice wins.
#[tokio::test]
async fn a_resent_attempt_stamps_its_own_first_content() {
    let model = Arc::new(Noticing(
        ScriptedModel::new(vec![text_response(&["done"])]),
        vec![
            ModelNotice::FirstContent,
            ModelNotice::Retrying {
                attempt: 1,
                max_retries: 3,
                delay_ms: 10,
                error: ModelError::Network {
                    message: "reset".to_owned(),
                },
            },
            ModelNotice::Resumed,
            ModelNotice::FirstContent,
        ],
    ));
    let (stop, sink) = run(model, Vec::new()).await;
    stop.unwrap();
    let calls = models(&sink);
    // Reads: the request start (10), the first attempt's notice (20), the second attempt's notice (30).
    assert_eq!(
        (
            calls[0].1.started_at_ms,
            calls[0].1.first_content_at_ms,
            calls[0].1.retries
        ),
        (10, Some(30), 1)
    );
}
