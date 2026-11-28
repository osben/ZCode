//! The Host's per-session tool-search mode in the main loop (specs/fork-rust-tool-search-mode.md): the request a session sends
//! follows its own mode, a failed read fails the run, and a `DeferredToolCall` runs as its target.

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::message::{ContentBlock, Message, ToolResultContent};
use rust_cli_kernel_api::model::ModelRequest;
use rust_cli_kernel_api::provider::ModelCapabilities;
use rust_cli_kernel_api::testing::{ScriptedModel, text_response, tool_use_response};
use rust_cli_kernel_api::tool::{
    PromptContext, Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext, text,
};
use rust_cli_kernel_api::tool_names::{DEFERRED_TOOL_CALL, LOCAL_TOOL_SEARCH, TOOL_SEARCH};
use rust_cli_kernel_api::tool_search_mode::{ToolSearchModeSource, ToolSearchModes};
use rust_cli_prompts::models::{HostToolSearchMode, ToolSearchSetting};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::tests::{parts, request, scope};

struct Fixed(Result<HostToolSearchMode, String>);

#[async_trait]
impl ToolSearchModeSource for Fixed {
    async fn read(&self, _session: &SessionId) -> Result<HostToolSearchMode, String> {
        self.0.clone()
    }
}

struct Plain {
    name: &'static str,
    defer: bool,
}

#[async_trait]
impl Tool for Plain {
    fn name(&self) -> &str {
        self.name
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn description(&self, _context: &PromptContext) -> String {
        format!("{} tool", self.name)
    }
    fn should_defer(&self) -> bool {
        self.defer
    }
    async fn call(
        &self,
        input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Ok(text(format!("{} ran with {input}", self.name)))
    }
}

fn pool() -> Vec<Arc<dyn Tool>> {
    [
        ("Read", false),
        ("WebFetch", true),
        (TOOL_SEARCH, false),
        (DEFERRED_TOOL_CALL, false),
    ]
    .into_iter()
    .map(|(name, defer)| Arc::new(Plain { name, defer }) as Arc<dyn Tool>)
    .collect()
}

fn modes(answer: Result<HostToolSearchMode, String>) -> Arc<ToolSearchModes> {
    Arc::new(ToolSearchModes::new(Arc::new(Fixed(answer))))
}

fn names(request: &ModelRequest) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

async fn first_request(
    modes: Option<Arc<ToolSearchModes>>,
    process: ToolSearchSetting,
    capabilities: Option<ModelCapabilities>,
) -> ModelRequest {
    let model =
        Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]).capabilities(capabilities));
    let request = request("hi");
    let mut parts = parts(model.clone(), pool());
    parts.limits.tool_search = process;
    parts.tool_search_modes = modes;
    let (scope, _sink) = scope(parts, &request, Abort::new());
    super::run(scope, request).await.unwrap();
    model.requests().remove(0)
}

#[tokio::test]
async fn a_local_host_mode_sends_the_local_search_tool_and_the_wrapper() {
    let request = first_request(
        Some(modes(Ok(HostToolSearchMode::Local))),
        ToolSearchSetting::On,
        None,
    )
    .await;
    assert_eq!(
        names(&request),
        [DEFERRED_TOOL_CALL, "Read", LOCAL_TOOL_SEARCH]
    );
}

#[tokio::test]
async fn an_off_host_mode_sends_every_tool_inline() {
    let request = first_request(
        Some(modes(Ok(HostToolSearchMode::Off))),
        ToolSearchSetting::On,
        None,
    )
    .await;
    assert_eq!(names(&request), ["Read", "WebFetch"]);
}

/// The Host value wins over the process setting (`ENABLE_TOOL_SEARCH`), which Node's app-server never reads.
#[tokio::test]
async fn the_host_mode_wins_over_the_process_setting() {
    let local = first_request(
        Some(modes(Ok(HostToolSearchMode::Local))),
        ToolSearchSetting::Off,
        None,
    )
    .await;
    assert_eq!(
        names(&local),
        [DEFERRED_TOOL_CALL, "Read", LOCAL_TOOL_SEARCH]
    );
    let off = first_request(
        Some(modes(Ok(HostToolSearchMode::Off))),
        ToolSearchSetting::On,
        None,
    )
    .await;
    assert_eq!(names(&off), ["Read", "WebFetch"]);
    // Without a Host (TUI, `-p`) the process setting applies.
    let process = first_request(None, ToolSearchSetting::On, None).await;
    assert_eq!(
        names(&process),
        [DEFERRED_TOOL_CALL, "Read", LOCAL_TOOL_SEARCH]
    );
}

/// Node `resolveToolSearchMode`: `auto` is local for a model that supports tool calls (Rust has no native mode, the one
/// known difference), and off for one that does not.
#[tokio::test]
async fn auto_is_local_for_a_tool_calling_model_and_off_otherwise() {
    let auto = || Some(modes(Ok(HostToolSearchMode::Auto)));
    let calling = first_request(auto(), ToolSearchSetting::On, None).await;
    assert_eq!(
        names(&calling),
        [DEFERRED_TOOL_CALL, "Read", LOCAL_TOOL_SEARCH]
    );
    let without = first_request(
        auto(),
        ToolSearchSetting::On,
        Some(ModelCapabilities {
            supports_tool_call: false,
            ..ModelCapabilities::default()
        }),
    )
    .await;
    assert_eq!(names(&without), ["Read", "WebFetch"]);
}

#[tokio::test]
async fn a_failed_host_read_fails_the_run_before_any_request() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let request = request("hi");
    let mut parts = parts(model.clone(), pool());
    parts.tool_search_modes = Some(modes(Err("the host is gone".to_owned())));
    let (scope, _sink) = scope(parts, &request, Abort::new());
    let error = super::run(scope, request).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("toolSearchMode could not be read"),
        "{error}"
    );
    assert!(model.requests().is_empty(), "no request was sent");
}

/// The wrapper runs as its target: the target's result comes back under the wrapper's call id, and the history keeps the
/// call the model made.
#[tokio::test]
async fn a_deferred_tool_call_runs_the_target_tool() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response(
            "toolu_1",
            DEFERRED_TOOL_CALL,
            &json!({"name": "WebFetch", "input": {"url": "u"}}),
        ),
        text_response(&["done"]),
    ]));
    let request = request("go");
    let mut parts = parts(model.clone(), pool());
    parts.tool_search_modes = Some(modes(Ok(HostToolSearchMode::Local)));
    let (scope, sink) = scope(parts, &request, Abort::new());
    super::run(scope, request).await.unwrap();
    let messages = sink.messages();
    let Message::Assistant(call) = &messages[0] else {
        panic!("the assistant message: {messages:?}");
    };
    assert!(matches!(
        &call.content[0],
        ContentBlock::ToolUse { name, .. } if name == DEFERRED_TOOL_CALL
    ));
    let Message::User(result) = &messages[1] else {
        panic!("the tool result: {messages:?}");
    };
    let ContentBlock::ToolResult {
        content, is_error, ..
    } = &result.content[0]
    else {
        panic!("a tool result");
    };
    assert!(!is_error, "{content:?}");
    assert_eq!(
        content,
        &[ToolResultContent::Text {
            text: "WebFetch ran with {\"url\":\"u\"}".to_owned()
        }]
    );
}

#[tokio::test]
async fn a_deferred_tool_call_on_a_resident_tool_is_refused() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response(
            "toolu_1",
            DEFERRED_TOOL_CALL,
            &json!({"name": "Read", "input": {}}),
        ),
        text_response(&["done"]),
    ]));
    let request = request("go");
    let mut parts = parts(model.clone(), pool());
    parts.tool_search_modes = Some(modes(Ok(HostToolSearchMode::Local)));
    let (scope, sink) = scope(parts, &request, Abort::new());
    super::run(scope, request).await.unwrap();
    let messages = sink.messages();
    let Message::User(result) = &messages[1] else {
        panic!("the tool result: {messages:?}");
    };
    assert!(matches!(
        &result.content[0],
        ContentBlock::ToolResult { is_error: true, content, .. }
            if format!("{content:?}").contains("Call Read directly using its normal tool call")
    ));
}

/// With the mode off the wrapper does not exist for the request: a call to it is refused, not run.
#[tokio::test]
async fn a_deferred_tool_call_is_refused_when_the_mode_is_off() {
    let model = Arc::new(ScriptedModel::new(vec![
        tool_use_response(
            "toolu_1",
            DEFERRED_TOOL_CALL,
            &json!({"name": "WebFetch", "input": {}}),
        ),
        text_response(&["done"]),
    ]));
    let request = request("go");
    let mut parts = parts(model.clone(), pool());
    parts.tool_search_modes = Some(modes(Ok(HostToolSearchMode::Off)));
    let (scope, sink) = scope(parts, &request, Abort::new());
    super::run(scope, request).await.unwrap();
    let messages = sink.messages();
    let Message::User(result) = &messages[1] else {
        panic!("the tool result: {messages:?}");
    };
    assert!(matches!(
        &result.content[0],
        ContentBlock::ToolResult { is_error: true, content, .. }
            if format!("{content:?}").contains("not available for this request")
    ));
}

/// Node `exposure.ts` (an off mode has no announcement) and `history.ts` (`hideAnnouncements`): a session reopened with the
/// Host mode off keeps the announcements it wrote under local, but the request does not carry them.
#[tokio::test]
async fn a_stored_deferred_listing_is_hidden_when_the_mode_is_off() {
    use rust_cli_kernel_api::ids::MessageId;
    use rust_cli_kernel_api::message::AttachmentMessage;
    let sent = |host: HostToolSearchMode| async move {
        let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
        let mut request = request("hi");
        request.messages.insert(
            0,
            Message::Attachment(AttachmentMessage {
                id: MessageId::new("att_1"),
                source: "deferred_tools_delta".to_owned(),
                text: "STORED-DEFERRED-LISTING".to_owned(),
                data: json!({"addedNames": ["WebFetch"], "removedNames": []}),
            }),
        );
        let mut parts = parts(model.clone(), pool());
        parts.tool_search_modes = Some(modes(Ok(host)));
        let (scope, _sink) = scope(parts, &request, Abort::new());
        super::run(scope, request).await.unwrap();
        format!("{:?}", model.requests()[0].messages)
    };
    assert!(
        sent(HostToolSearchMode::Local)
            .await
            .contains("STORED-DEFERRED-LISTING")
    );
    assert!(
        !sent(HostToolSearchMode::Off)
            .await
            .contains("STORED-DEFERRED-LISTING")
    );
}
