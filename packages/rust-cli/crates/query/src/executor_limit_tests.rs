//! Fork: the Host's automation create limit closes the turn's tool recovery (Node `AutomationCreateLimitError`,
//! specs/fork-rust-automations.md "Create limit").

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::hooks::HookEventName;
use rust_cli_kernel_api::message::{ContentBlock, Message, ToolResultContent};
use rust_cli_kernel_api::orchestration::{QueryStop, ToolExecution, ToolExecutor};
use rust_cli_kernel_api::testing::{DirectExecutor, FakeTool, ScriptedModel, text_response};
use rust_cli_kernel_api::tool::{Tool, ToolProgress, ToolUseContext};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::tests::tool_uses;
use crate::run::tests::{parts, request, scope};

/// Runs the tools like the direct executor, but the call `t1` fails with the create limit, and every started id is
/// recorded.
struct LimitOnFirst(Mutex<Vec<String>>);

#[async_trait]
impl ToolExecutor for LimitOnFirst {
    async fn execute(
        &self,
        tool: Arc<dyn Tool>,
        input: Value,
        context: ToolUseContext,
        progress: mpsc::Sender<ToolProgress>,
        started: Arc<dyn rust_cli_kernel_api::orchestration::ToolStart>,
    ) -> ToolExecution {
        let id = context.tool_use.as_str().to_owned();
        self.0.lock().unwrap().push(id.clone());
        let mut execution = DirectExecutor
            .execute(tool, input, context, progress, started)
            .await;
        if id == "t1" {
            execution.automation_limit = true;
        }
        execution
    }
}

fn result_texts(messages: &[Message]) -> Vec<(String, String)> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => match &user.content[0] {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => Some((
                    tool_use_id.to_string(),
                    content
                        .iter()
                        .filter_map(|part| match part {
                            ToolResultContent::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect(),
                )),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn assistant_texts(messages: &[Message]) -> Vec<Vec<String>> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Assistant(assistant) => Some(
                assistant
                    .content
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text } => text.clone(),
                        ContentBlock::ToolUse { id, .. } => format!("tool_use {id}"),
                        other => format!("{other:?}"),
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

fn fixtures() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(FakeTool::new("CronCreate", false, "created")),
        Arc::new(FakeTool::new("Read", false, "read")),
    ]
}

/// The calls queued behind the failed create do not run; each answers with Node's cancel text. The next request has no
/// tools, and its text reply ends the turn.
#[tokio::test]
async fn the_limit_cancels_the_rest_of_the_batch_and_the_next_request_has_no_tools() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(&[("t1", "CronCreate", json!({})), ("t2", "Read", json!({}))]),
        text_response(&["Please delete a task first."]),
        text_response(&["not requested"]),
    ]));
    let executor = Arc::new(LimitOnFirst(Mutex::default()));
    let mut parts = parts(model.clone(), fixtures());
    parts.executor = executor.clone();
    let request = request("go");
    let (scope, sink) = scope(parts, &request, Abort::new());
    assert_eq!(
        crate::run::run(scope, request).await.unwrap(),
        QueryStop::Completed
    );
    assert_eq!(*executor.0.lock().unwrap(), ["t1"]);
    let results = result_texts(&sink.messages());
    assert_eq!(results[0].0, "t1");
    assert_eq!(results[1].0, "t2");
    assert_eq!(
        results[1].1,
        "Tool cancelled because a previous tool result requested a turn stop."
    );
    let requests = model.requests();
    assert_eq!(requests.len(), 2, "the continuation is the last request");
    assert!(!requests[0].tools.is_empty());
    assert!(requests[1].tools.is_empty());
}

/// Tool calls in the continuation's reply are dropped; with no text left the reply becomes the fallback, in the
/// language of the turn's input. No tool runs and no further request is made.
#[tokio::test]
async fn a_tool_only_reply_after_the_limit_becomes_the_english_fallback() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(&[("t1", "CronCreate", json!({}))]),
        tool_uses(&[("t3", "Read", json!({}))]),
        text_response(&["not requested"]),
    ]));
    let executor = Arc::new(LimitOnFirst(Mutex::default()));
    let mut parts = parts(model.clone(), fixtures());
    parts.executor = executor.clone();
    let request = request("remind me daily");
    let (scope, sink) = scope(parts, &request, Abort::new());
    assert_eq!(
        crate::run::run(scope, request).await.unwrap(),
        QueryStop::Completed
    );
    assert_eq!(*executor.0.lock().unwrap(), ["t1"]);
    assert_eq!(model.requests().len(), 2);
    let assistants = assistant_texts(&sink.messages());
    assert_eq!(assistants[0], ["tool_use t1"]);
    assert_eq!(
        assistants[1],
        [
            "The limit of 20 scheduled tasks has been reached, so no task was created. Manually delete an existing task on the Automations page, then try again."
        ]
    );
}

#[tokio::test]
async fn an_empty_reply_after_the_limit_is_the_chinese_fallback_for_a_han_input() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(&[("t1", "CronCreate", json!({}))]),
        text_response(&[""]),
    ]));
    let mut parts = parts(model.clone(), fixtures());
    parts.executor = Arc::new(LimitOnFirst(Mutex::default()));
    let request = request("每天提醒我");
    let (scope, sink) = scope(parts, &request, Abort::new());
    assert_eq!(
        crate::run::run(scope, request).await.unwrap(),
        QueryStop::Completed
    );
    let assistants = assistant_texts(&sink.messages());
    assert_eq!(
        assistants[1],
        ["定时任务已达到 20 个上限，本次未创建。请前往“自动化”手动删除一个已有任务后重试。"]
    );
}

/// A Stop hook that always blocks, and the events it saw.
#[derive(Default)]
struct BlockingStop(Mutex<Vec<HookEventName>>);

#[async_trait]
impl rust_cli_kernel_api::hooks::HookRunner for BlockingStop {
    async fn run(
        &self,
        event: rust_cli_kernel_api::hooks::HookEvent,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> rust_cli_kernel_api::hooks::HookOutcome {
        self.0.lock().unwrap().push(event.name);
        rust_cli_kernel_api::hooks::HookOutcome {
            blocking_error: Some("keep going".to_owned()),
            ..Default::default()
        }
    }
}

/// The reply of the text-only continuation ends the turn without the Stop hooks: a hook that would block does not run,
/// so the turn does not get another request.
#[tokio::test]
async fn the_continuation_reply_ends_the_turn_without_stop_hooks() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(&[("t1", "CronCreate", json!({}))]),
        text_response(&["Delete a task first."]),
        text_response(&["not requested"]),
    ]));
    let hooks = Arc::new(BlockingStop::default());
    let mut parts = parts(model.clone(), fixtures());
    parts.executor = Arc::new(LimitOnFirst(Mutex::default()));
    parts.hooks = hooks.clone();
    let request = request("go");
    let (scope, _sink) = scope(parts, &request, Abort::new());
    assert_eq!(
        crate::run::run(scope, request).await.unwrap(),
        QueryStop::Completed
    );
    assert_eq!(model.requests().len(), 2);
    assert!(
        !hooks.0.lock().unwrap().contains(&HookEventName::Stop),
        "no Stop hook after the limit"
    );
}

/// A steer waiting at the tool boundary is not drained into the continuation.
#[tokio::test]
async fn a_queued_steer_is_not_absorbed_into_the_continuation() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(&[("t1", "CronCreate", json!({}))]),
        text_response(&["Delete a task first."]),
    ]));
    let mut parts = parts(model.clone(), fixtures());
    parts.executor = Arc::new(LimitOnFirst(Mutex::default()));
    let request = request("go");
    let sink = Arc::new(rust_cli_kernel_api::testing::RecordingSink::default());
    sink.steer("also check b");
    let scope = Arc::new(crate::RunScope::new(
        &request,
        sink.clone(),
        parts,
        Abort::new(),
    ));
    assert_eq!(
        crate::run::run(scope, request).await.unwrap(),
        QueryStop::Completed
    );
    assert!(
        !sink.messages().iter().any(|message| matches!(
            message,
            Message::Attachment(attachment) if attachment.source == "queued_command"
        )),
        "the steer stays queued"
    );
}
