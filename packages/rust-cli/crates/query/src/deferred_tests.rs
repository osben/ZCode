use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
use rust_cli_kernel_api::mcp::McpToolInfo;
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, ToolResultContent, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::tool::{ToolError, ToolOutput, ToolProgress, ToolUseContext};
use rust_cli_kernel_api::tool_names::{DEFERRED_TOOL_CALL, LOCAL_TOOL_SEARCH};
use serde_json::Value;
use tokio::sync::mpsc;

use rust_cli_prompts::models::ToolSearchMode;

use super::*;

/// 只有名字与延迟标记的工具。
struct Named {
    name: &'static str,
    defer: bool,
    /// MCP 工具的来源（名字以 `mcp__` 开头的）。
    mcp: Option<McpToolInfo>,
    strict: bool,
}

#[async_trait]
impl Tool for Named {
    fn strict(&self) -> bool {
        self.strict
    }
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
    fn mcp_info(&self) -> Option<&McpToolInfo> {
        self.mcp.as_ref()
    }
    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Unsupported {
            what: "test".to_owned(),
        })
    }
}

fn tool(name: &'static str, defer: bool) -> Arc<dyn Tool> {
    Arc::new(Named {
        name,
        defer,
        strict: false,
        mcp: name.starts_with("mcp__").then(|| McpToolInfo {
            server: "s".to_owned(),
            tool: name.to_owned(),
            always_load: false,
        }),
    })
}

fn pool() -> Vec<Arc<dyn Tool>> {
    vec![
        tool("Write", false),
        tool("Bash", false),
        tool("mcp__srv__ping", false),
        tool("WebFetch", true),
        tool(TOOL_SEARCH, false),
        tool("Read", false),
        tool("NotebookEdit", true),
    ]
}

fn prompt() -> PromptContext {
    PromptContext {
        tool_names: Vec::new(),
        mode: PermissionMode::Default,
    }
}

fn names(wire: &WireTools) -> Vec<&str> {
    wire.definitions
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

fn referencing(name: &str) -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("m1"),
        content: vec![ContentBlock::ToolResult {
            tool_use_id: ToolUseId::new("t1"),
            content: vec![ToolResultContent::ToolReference {
                tool_name: name.to_owned(),
            }],
            is_error: false,
        }],
        origin: UserOrigin::ToolResult {
            assistant: MessageId::new("a1"),
        },
    })
}

#[test]
fn deferred_tools_stay_out_until_referenced_and_the_placeholder_is_second_to_last() {
    let wire = wire_tools(
        &pool(),
        &[],
        &prompt(),
        (ToolSearchMode::Native, ToolOrder::ByName),
    );
    // 内置按名字排序、MCP 在后（MCP 工具一律延迟）；占位工具在倒数第二位（在 Write 之前）。
    assert_eq!(
        names(&wire),
        ["Bash", "Read", TOOL_SEARCH, PLACEHOLDER, "Write"]
    );
    assert_eq!(wire.flags.keys().collect::<Vec<_>>(), [PLACEHOLDER]);
    let placeholder = &wire.definitions[3];
    assert_eq!(placeholder.description, PLACEHOLDER_DESCRIPTION);
    assert_eq!(
        placeholder.input_schema,
        json!({"type": "object", "properties": {}})
    );

    let history = [referencing("WebFetch"), referencing("mcp__srv__ping")];
    let wire = wire_tools(
        &pool(),
        &history,
        &prompt(),
        (ToolSearchMode::Native, ToolOrder::ByName),
    );
    assert_eq!(
        names(&wire),
        [
            "Bash",
            "Read",
            TOOL_SEARCH,
            "WebFetch",
            "Write",
            PLACEHOLDER,
            "mcp__srv__ping"
        ]
    );
    assert!(wire.flags["WebFetch"].defer_loading);
    assert!(wire.flags["mcp__srv__ping"].defer_loading);
    assert!(!wire.flags.contains_key("Bash"));
}

#[test]
fn without_support_every_tool_is_inline_and_tool_search_is_dropped() {
    let wire = wire_tools(
        &pool(),
        &[],
        &prompt(),
        (ToolSearchMode::Off, ToolOrder::ByName),
    );
    assert_eq!(
        names(&wire),
        [
            "Bash",
            "NotebookEdit",
            "Read",
            "WebFetch",
            "Write",
            "mcp__srv__ping"
        ]
    );
    assert!(wire.flags.is_empty());
    // 没有延迟工具时也不启用。
    let plain = vec![tool("Read", false), tool(TOOL_SEARCH, false)];
    let wire = wire_tools(
        &plain,
        &[],
        &prompt(),
        (ToolSearchMode::Native, ToolOrder::ByName),
    );
    assert_eq!(names(&wire), ["Read"]);
}

fn content(message: &Message) -> Vec<ContentBlock> {
    match message {
        Message::User(user) => user.content.clone(),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn referenced_results_get_the_tool_loaded_note_and_unavailable_ones_are_dropped() {
    let message = referencing("WebFetch");
    let available = vec!["WebFetch".to_owned()];
    // 启用时：保留引用，末尾加 `Tool loaded.`；已有说明时不再加。
    let sent = tool_references(&message, ToolSearchMode::Native, &available);
    let blocks = content(&sent);
    assert_eq!(blocks.len(), 2);
    assert_eq!(
        blocks[1],
        ContentBlock::Text {
            text: "Tool loaded.".to_owned()
        }
    );
    assert_eq!(
        content(&tool_references(&sent, ToolSearchMode::Native, &available)).len(),
        2
    );
    // 工具不在了 / 没有启用：引用去掉，换成占位文本，不加说明。
    let gone = tool_references(&message, ToolSearchMode::Native, &[]);
    let removed = |blocks: Vec<ContentBlock>| match &blocks[..] {
        [ContentBlock::ToolResult { content, .. }] => content.clone(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(
        removed(content(&gone)),
        [ToolResultContent::Text {
            text: "[Tool references removed - tools no longer available]".to_owned()
        }]
    );
    assert_eq!(
        removed(content(&tool_references(
            &message,
            ToolSearchMode::Off,
            &available
        ))),
        [ToolResultContent::Text {
            text: "[Tool references removed - tool search not enabled]".to_owned()
        }]
    );
    // 没有引用的消息原样借用。
    let plain = Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("m2"),
        content: vec![ContentBlock::Text {
            text: "hi".to_owned(),
        }],
        origin: UserOrigin::Human,
    });
    assert!(matches!(
        tool_references(&plain, ToolSearchMode::Native, &available),
        std::borrow::Cow::Borrowed(_)
    ));
}

/// 压缩之后（docs/specs/rust-cli/compact.md §3.5）：边界带着压缩前已加载的工具，它们照样发出（带 `defer_loading`），
/// 模型不用再加载一次。
#[test]
fn tools_loaded_before_compaction_stay_on_the_wire() {
    use rust_cli_kernel_api::message::{CompactBoundary, CompactTrigger, SystemMessage};
    let boundary = Message::System(SystemMessage::CompactBoundary(CompactBoundary {
        id: MessageId::new("b1"),
        trigger: CompactTrigger::Auto,
        pre_tokens: 1,
        summary: MessageId::new("s1"),
        preserved: None,
        discovered_tools: vec!["mcp__srv__ping".to_owned()],
    }));
    let history = [boundary, referencing("WebFetch")];
    let wire = wire_tools(
        &pool(),
        &history,
        &prompt(),
        (ToolSearchMode::Native, ToolOrder::ByName),
    );
    assert_eq!(
        names(&wire),
        [
            "Bash",
            "Read",
            TOOL_SEARCH,
            "WebFetch",
            "Write",
            PLACEHOLDER,
            "mcp__srv__ping"
        ]
    );
    assert!(wire.flags["mcp__srv__ping"].defer_loading);
}

/// Local mode (specs/fork-rust-tool-search-mode.md, Node `buildToolExposure`): the request carries the search tool under its
/// local name and the `DeferredToolCall` wrapper, never a deferred tool (a search reference does not load it), and no
/// `defer_loading` flag or placeholder. Only a tool a compaction boundary carried over is promoted to a resident tool.
#[test]
fn local_tool_search_sends_the_local_name_the_wrapper_and_no_deferred_tool() {
    let mut local_pool = pool();
    local_pool.push(tool(DEFERRED_TOOL_CALL, false));
    let wire = wire_tools(
        &local_pool,
        &[],
        &prompt(),
        (ToolSearchMode::Local, ToolOrder::ByName),
    );
    assert_eq!(
        names(&wire),
        [
            "Bash",
            DEFERRED_TOOL_CALL,
            "Read",
            LOCAL_TOOL_SEARCH,
            "Write"
        ]
    );
    assert!(wire.flags.is_empty(), "{:?}", wire.flags);
    assert_eq!(wire.mode, ToolSearchMode::Local);
    let search = wire
        .definitions
        .iter()
        .find(|tool| tool.name == LOCAL_TOOL_SEARCH)
        .unwrap();
    let node = rust_cli_prompts::definition(LOCAL_TOOL_SEARCH);
    assert_eq!(search.description, node.description);
    assert_eq!(search.input_schema, node.schema);

    // A reference does not load a tool in the local mode; a boundary's carried tool is resident.
    use rust_cli_kernel_api::message::{CompactBoundary, CompactTrigger, SystemMessage};
    let boundary = Message::System(SystemMessage::CompactBoundary(CompactBoundary {
        id: MessageId::new("b1"),
        trigger: CompactTrigger::Auto,
        pre_tokens: 1,
        summary: MessageId::new("s1"),
        preserved: None,
        discovered_tools: vec!["mcp__srv__ping".to_owned()],
    }));
    let history = [boundary, referencing("WebFetch")];
    let wire = wire_tools(
        &local_pool,
        &history,
        &prompt(),
        (ToolSearchMode::Local, ToolOrder::ByName),
    );
    assert_eq!(
        names(&wire),
        [
            "Bash",
            DEFERRED_TOOL_CALL,
            "Read",
            LOCAL_TOOL_SEARCH,
            "Write",
            "mcp__srv__ping"
        ]
    );
    assert!(wire.flags.is_empty(), "{:?}", wire.flags);

    // Without a deferred tool the local mode is off: both control tools go, every tool is inline.
    let plain = vec![
        tool("Read", false),
        tool(TOOL_SEARCH, false),
        tool(DEFERRED_TOOL_CALL, false),
    ];
    let wire = wire_tools(
        &plain,
        &[],
        &prompt(),
        (ToolSearchMode::Local, ToolOrder::ByName),
    );
    assert_eq!(names(&wire), ["Read"]);
    assert_eq!(wire.mode, ToolSearchMode::Off);
    // Off keeps every deferred tool inline and has neither control tool.
    let wire = wire_tools(
        &local_pool,
        &[],
        &prompt(),
        (ToolSearchMode::Off, ToolOrder::ByName),
    );
    assert!(!names(&wire).contains(&DEFERRED_TOOL_CALL));
    assert!(!names(&wire).contains(&TOOL_SEARCH));
    assert!(names(&wire).contains(&"WebFetch"));
}

/// Node `controlsAvailable` (exposure.ts): the local mode needs `DeferredToolCall` as well as the search tool. A child
/// that has the search tool but not the wrapper would otherwise lose its deferred tools; the mode is off for it and every
/// tool is inline.
#[test]
fn the_local_mode_needs_the_wrapper_or_it_is_off() {
    let wire = wire_tools(
        &pool(),
        &[],
        &prompt(),
        (ToolSearchMode::Local, ToolOrder::ByName),
    );
    assert_eq!(wire.mode, ToolSearchMode::Off);
    assert_eq!(
        names(&wire),
        [
            "Bash",
            "NotebookEdit",
            "Read",
            "WebFetch",
            "Write",
            "mcp__srv__ping"
        ]
    );
}

fn assistant_calling(id: &str, call: &str, name: &str) -> Message {
    Message::Assistant(AssistantMessage {
        id: MessageId::new(id),
        content: vec![ContentBlock::ToolUse {
            id: ToolUseId::new(call),
            name: name.to_owned(),
            input: json!({"query": "select:WebFetch"}),
        }],
        model: "m".to_owned(),
        stop_reason: None,
        usage: None,
    })
}

fn result_of(call: &str, content: Vec<ToolResultContent>, is_error: bool) -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new(format!("r_{call}")),
        content: vec![ContentBlock::ToolResult {
            tool_use_id: ToolUseId::new(call),
            content,
            is_error,
        }],
        origin: UserOrigin::ToolResult {
            assistant: MessageId::new("a1"),
        },
    })
}

fn reference(name: &str) -> ToolResultContent {
    ToolResultContent::ToolReference {
        tool_name: name.to_owned(),
    }
}

fn text_item(text: &str) -> ToolResultContent {
    ToolResultContent::Text {
        text: text.to_owned(),
    }
}

fn project(messages: &[Message], tools: &[Arc<dyn Tool>]) -> Vec<Message> {
    let refs: Vec<&Message> = messages.iter().collect();
    local_projection(&refs, tools, &prompt(), &Default::default())
        .into_iter()
        .map(Cow::into_owned)
        .collect()
}

fn results(message: &Message) -> Vec<ToolResultContent> {
    let Message::User(user) = message else {
        panic!("a user message");
    };
    user.content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// A successful search result expands its references into one `<functions>` block of Node's `<function>` lines, then the
/// first-load reminder; an unavailable tool's reference is dropped (Node `projectToolReferences`, local).
#[test]
fn a_local_search_result_becomes_definitions_and_a_loaded_reminder() {
    let history = [
        assistant_calling("a1", "t1", LOCAL_TOOL_SEARCH),
        result_of(
            "t1",
            vec![
                reference("WebFetch"),
                reference("Gone"),
                reference("NotebookEdit"),
            ],
            false,
        ),
    ];
    let sent = project(&history, &pool());
    let line = |name: &str| {
        rust_cli_prompts::tool_search_local::function_definition(
            name,
            &format!("{name} tool"),
            &json!({"type": "object"}),
        )
    };
    assert_eq!(
        results(&sent[1]),
        [
            text_item(&rust_cli_prompts::tool_search_local::functions_block(&[
                line("WebFetch"),
                line("NotebookEdit")
            ])),
            text_item(&rust_cli_prompts::tool_search_local::loaded_reminder(&[
                "WebFetch".to_owned(),
                "NotebookEdit".to_owned()
            ])),
        ]
    );
    // Nothing is left to reference, so a second projection is a no-op.
    assert_eq!(project(&sent, &pool()), sent);
    // All references unavailable: Node's placeholder text.
    let gone = [
        assistant_calling("a1", "t1", LOCAL_TOOL_SEARCH),
        result_of("t1", vec![reference("Gone")], false),
    ];
    assert_eq!(
        results(&project(&gone, &pool())[1]),
        [text_item(
            "[Tool references removed - tools no longer available]"
        )]
    );
}

/// A result the model has already seen gets the already-loaded reminder and no second definition; results of one batch
/// do not dedupe each other because the model has not seen them yet (Node `visible` and `pending`).
#[test]
fn a_repeated_search_says_the_definition_is_already_available() {
    let history = [
        assistant_calling("a1", "t1", TOOL_SEARCH),
        result_of("t1", vec![reference("WebFetch")], false),
        assistant_calling("a2", "t2", LOCAL_TOOL_SEARCH),
        result_of("t2", vec![reference("WebFetch")], false),
    ];
    let sent = project(&history, &pool());
    assert_eq!(
        results(&sent[3]),
        [text_item(
            &rust_cli_prompts::tool_search_local::already_loaded_reminder(&["WebFetch".to_owned()])
        )]
    );
    // The same two results in one batch (no assistant message between): both carry the definition.
    let batch = [
        assistant_calling("a1", "t1", LOCAL_TOOL_SEARCH),
        result_of("t1", vec![reference("WebFetch")], false),
        result_of("t2", vec![reference("WebFetch")], false),
    ];
    let sent = project(&batch, &pool());
    assert!(results(&sent[2]).iter().any(|item| matches!(
        item,
        ToolResultContent::Text { text } if text.starts_with("<functions>")
    )));
}

/// A stored `ToolSearch` call is sent as `LocalToolSearch` and the other way round; the stored history is not changed.
#[test]
fn search_calls_are_renamed_in_the_request_copy_only() {
    let history = [assistant_calling("a1", "t1", TOOL_SEARCH)];
    let sent = project(&history, &pool());
    let name = |message: &Message| match message {
        Message::Assistant(assistant) => match &assistant.content[0] {
            ContentBlock::ToolUse { name, .. } => name.clone(),
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    assert_eq!(name(&sent[0]), LOCAL_TOOL_SEARCH);
    assert_eq!(name(&history[0]), TOOL_SEARCH);
    let again = project(&sent, &pool());
    assert_eq!(name(&again[0]), LOCAL_TOOL_SEARCH);
}

/// A reference in the result of another tool (a carried definition) expands too, but gets no loaded reminder: only a
/// successful search announces a first load.
#[test]
fn a_reference_outside_a_search_result_has_no_reminder() {
    let history = [
        assistant_calling("a1", "t1", "Read"),
        result_of("t1", vec![reference("WebFetch")], false),
    ];
    let sent = project(&history, &pool());
    assert_eq!(results(&sent[1]).len(), 1);
}

#[test]
fn a_strict_tool_carries_the_strict_flag_on_the_wire() {
    let strict: Arc<dyn Tool> = Arc::new(Named {
        name: "Submit",
        defer: false,
        mcp: None,
        strict: true,
    });
    let tools = vec![tool("Read", false), strict];
    for mode in [ToolSearchMode::Off, ToolSearchMode::Local] {
        let wire = wire_tools(&tools, &[], &prompt(), (mode, ToolOrder::ByName));
        assert_eq!(
            wire.flags.get("Submit"),
            Some(&ToolFlags {
                strict: true,
                ..ToolFlags::default()
            })
        );
        assert!(!wire.flags.contains_key("Read"));
    }
}
