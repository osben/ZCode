//! The nested AGENTS.md reminder in the tool result (specs/fork-rust-nested-agents-md.md, N2, N8, N9): the executor asks the
//! context builder when a call that returned has its result, and the committed result carries the reminder while the
//! `ToolFinished` event keeps the raw output.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::abort::{Abort, AbortReason};
use rust_cli_kernel_api::message::{ContentBlock, Message, ToolResultContent};
use rust_cli_kernel_api::nested_instructions::{NestedCall, NestedReservation};
use rust_cli_kernel_api::orchestration::{
    BuiltContext, ContextBuilder, ContextRequest, OrchestrationError, QueryEvent, QueryStop,
    ToolExecution, ToolExecutor,
};
use rust_cli_kernel_api::testing::{DirectExecutor, FakeTool, ScriptedModel, text_response};
use rust_cli_kernel_api::tool::{Tool, ToolProgress, ToolUseContext};
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::sync::mpsc;

use super::tests::tool_uses;
use crate::run::tests::{parts, request, scope};

/// What the mock saw of one call.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    tool: String,
    path: String,
    text: String,
    history: usize,
}

/// A context builder that delivers one reminder per `file_path` folder once, through the reservation as Node's discovery
/// does, and records what it was asked.
struct Reminding {
    asked: Mutex<Vec<Asked>>,
}

#[async_trait]
impl ContextBuilder for Reminding {
    async fn build(
        &self,
        _request: ContextRequest,
        _history: &[Message],
    ) -> Result<BuiltContext, OrchestrationError> {
        Ok(BuiltContext {
            system: Vec::new(),
            attachments: Vec::new(),
        })
    }

    async fn tool_result_reminder(
        &self,
        call: NestedCall<'_>,
        history: &[Message],
        reservation: &mut NestedReservation,
    ) -> Option<String> {
        let path = call.input["file_path"].as_str().unwrap_or("").to_owned();
        self.asked.lock().unwrap().push(Asked {
            tool: call.tool.to_owned(),
            path: path.clone(),
            text: call.text.to_owned(),
            history: history.len(),
        });
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let key = format!("{folder}/AGENTS.md");
        let none = HashSet::new();
        match reservation.reserve(&key, 10, 100, &none) {
            rust_cli_kernel_api::nested_instructions::Reserved::Reserved => Some(format!(
                "<system-reminder>\n[nested-agents-md path=\"{key}\" bytes=10]\nbody\n</system-reminder>"
            )),
            _ => None,
        }
    }
}

/// Marks the calls of the named tools as returned, as the tool pipeline does, and can fail one by name.
struct Returning {
    returned: bool,
    abort_after: Option<Abort>,
}

#[async_trait]
impl ToolExecutor for Returning {
    async fn execute(
        &self,
        tool: Arc<dyn Tool>,
        input: Value,
        context: ToolUseContext,
        progress: mpsc::Sender<ToolProgress>,
        started: Arc<dyn rust_cli_kernel_api::orchestration::ToolStart>,
    ) -> ToolExecution {
        let mut execution = DirectExecutor
            .execute(tool, input, context, progress, started)
            .await;
        execution.returned = self.returned;
        if let Some(abort) = &self.abort_after {
            abort.abort(AbortReason::User);
        }
        execution
    }
}

struct Outcome {
    asked: Vec<Asked>,
    results: Vec<(String, String)>,
    finished: Vec<(String, String)>,
}

fn text_of(content: &[ToolResultContent]) -> String {
    content
        .iter()
        .filter_map(ToolResultContent::text)
        .collect::<Vec<_>>()
        .join("|")
}

async fn run_with(
    calls: &[(&str, &str, Value)],
    executor: Returning,
    tools: Vec<Arc<dyn Tool>>,
) -> Outcome {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(calls),
        text_response(&["done"]),
    ]));
    let context = Arc::new(Reminding {
        asked: Mutex::new(Vec::new()),
    });
    let mut parts = parts(model, tools);
    parts.context = context.clone();
    parts.executor = Arc::new(executor);
    let request = request("go");
    let (scope, sink) = scope(parts, &request, Abort::new());
    let _ = crate::run::run(scope, request).await;
    let mut results = Vec::new();
    for message in sink.messages() {
        if let Message::User(user) = message {
            for block in user.content {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = block
                {
                    results.push((tool_use_id.to_string(), text_of(&content)));
                }
            }
        }
    }
    let finished = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            QueryEvent::ToolFinished { tool_use, output } => {
                Some((tool_use.to_string(), text_of(&output.content)))
            }
            _ => None,
        })
        .collect();
    let asked = context.asked.lock().unwrap().clone();
    Outcome {
        asked,
        results,
        finished,
    }
}

fn read_tool() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(FakeTool::new("Read", true, "file text"))]
}

fn returning() -> Returning {
    Returning {
        returned: true,
        abort_after: None,
    }
}

#[tokio::test]
async fn the_committed_result_carries_the_reminder_and_the_event_the_raw_output() {
    let got = run_with(
        &[("t1", "Read", json!({ "file_path": "/w/pkg/a.ts" }))],
        returning(),
        read_tool(),
    )
    .await;
    assert_eq!(
        got.results,
        [(
            "t1".to_owned(),
            "file text\n\n<system-reminder>\n[nested-agents-md path=\"/w/pkg/AGENTS.md\" bytes=10]\nbody\n</system-reminder>"
                .to_owned()
        )]
    );
    assert_eq!(got.finished, [("t1".to_owned(), "file text".to_owned())]);
    assert_eq!(
        got.asked,
        [Asked {
            tool: "Read".to_owned(),
            path: "/w/pkg/a.ts".to_owned(),
            text: "file text".to_owned(),
            history: 1,
        }]
    );
}

#[tokio::test]
async fn a_call_that_did_not_return_is_not_asked() {
    let got = run_with(
        &[("t1", "Read", json!({ "file_path": "/w/pkg/a.ts" }))],
        Returning {
            returned: false,
            abort_after: None,
        },
        read_tool(),
    )
    .await;
    assert!(got.asked.is_empty());
    assert_eq!(got.results, [("t1".to_owned(), "file text".to_owned())]);
}

#[tokio::test]
async fn an_aborted_call_gets_no_reminder() {
    let model = Arc::new(ScriptedModel::new(vec![tool_uses(&[(
        "t1",
        "Read",
        json!({ "file_path": "/w/pkg/a.ts" }),
    )])]));
    let context = Arc::new(Reminding {
        asked: Mutex::new(Vec::new()),
    });
    let mut parts = parts(model, read_tool());
    parts.context = context.clone();
    let abort = Abort::new();
    parts.executor = Arc::new(Returning {
        returned: true,
        abort_after: Some(abort.clone()),
    });
    let request = request("go");
    let (scope, _sink) = scope(parts, &request, abort);
    let _ = crate::run::run(scope, request).await;
    assert!(context.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn two_calls_of_one_response_share_the_reservation_and_see_the_history_so_far() {
    let got = run_with(
        &[
            ("t1", "Read", json!({ "file_path": "/w/pkg/a.ts" })),
            ("t2", "Read", json!({ "file_path": "/w/pkg/b.ts" })),
            ("t3", "Read", json!({ "file_path": "/w/other/c.ts" })),
        ],
        returning(),
        read_tool(),
    )
    .await;
    let delivered: Vec<&str> = got
        .results
        .iter()
        .map(|(id, text)| {
            if text.contains("nested-agents-md") {
                id.as_str()
            } else {
                "-"
            }
        })
        .collect();
    // The second call finds the first one's reservation; another folder delivers.
    assert_eq!(delivered, ["t1", "-", "t3"]);
    assert_eq!(got.asked.len(), 3);
}

#[tokio::test]
async fn a_result_of_images_is_not_asked() {
    use rust_cli_kernel_api::message::ImageSource;
    struct Pictures;
    #[async_trait]
    impl ToolExecutor for Pictures {
        async fn execute(
            &self,
            tool: Arc<dyn Tool>,
            input: Value,
            context: ToolUseContext,
            progress: mpsc::Sender<ToolProgress>,
            started: Arc<dyn rust_cli_kernel_api::orchestration::ToolStart>,
        ) -> ToolExecution {
            let mut execution = DirectExecutor
                .execute(tool, input, context, progress, started)
                .await;
            execution.returned = true;
            execution.output.content = vec![ToolResultContent::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".to_owned(),
                    data: "AA==".to_owned(),
                },
            }];
            execution
        }
    }
    let model = Arc::new(ScriptedModel::new(vec![
        tool_uses(&[("t1", "Read", json!({ "file_path": "/w/pkg/a.png" }))]),
        text_response(&["done"]),
    ]));
    let context = Arc::new(Reminding {
        asked: Mutex::new(Vec::new()),
    });
    let mut parts = parts(model, read_tool());
    parts.context = context.clone();
    parts.executor = Arc::new(Pictures);
    let request = request("go");
    let (scope, _sink) = scope(parts, &request, Abort::new());
    assert_eq!(
        crate::run::run(scope, request).await.unwrap(),
        QueryStop::Completed
    );
    assert!(context.asked.lock().unwrap().is_empty());
}

/// A context builder whose discovery stalls (a hung file system) after the user pressed Stop.
struct Stalled {
    abort: Abort,
}

#[async_trait]
impl ContextBuilder for Stalled {
    async fn build(
        &self,
        _request: ContextRequest,
        _history: &[Message],
    ) -> Result<BuiltContext, OrchestrationError> {
        Ok(BuiltContext {
            system: Vec::new(),
            attachments: Vec::new(),
        })
    }

    async fn tool_result_reminder(
        &self,
        _call: NestedCall<'_>,
        _history: &[Message],
        _reservation: &mut NestedReservation,
    ) -> Option<String> {
        self.abort.abort(AbortReason::User);
        std::future::pending().await
    }
}

#[tokio::test]
async fn stop_skips_a_discovery_that_is_stalled() {
    let model = Arc::new(ScriptedModel::new(vec![tool_uses(&[(
        "t1",
        "Read",
        json!({ "file_path": "/w/pkg/a.ts" }),
    )])]));
    let abort = Abort::new();
    let mut parts = parts(model, read_tool());
    parts.context = Arc::new(Stalled {
        abort: abort.clone(),
    });
    parts.executor = Arc::new(returning());
    let request = request("go");
    let (scope, _sink) = scope(parts, &request, abort);
    let ended = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::run::run(scope, request),
    )
    .await;
    assert!(ended.is_ok(), "the loop must not wait for the file system");
}
