//! 执行管线里的 hooks（docs/specs/rust-cli/hooks.md §6）。
//!
//! 事件的 payload 固定；PreToolUse 的决定与判决链的先后见 hooks.md §6。hook 的消息与停止请求随
//! [`ToolExecution`] 交给主循环。

use rust_cli_kernel_api::hooks::{
    HookContext, HookEvent, HookEventName, HookOutcome, NodeHookFields,
};
use rust_cli_kernel_api::message::{Message, ToolResultContent};
use rust_cli_kernel_api::orchestration::ToolExecution;
use rust_cli_kernel_api::permission::PermissionRule;
use rust_cli_kernel_api::side_effect;
use rust_cli_kernel_api::tool::{Tool, ToolOutput, ToolUseContext};
use rust_cli_kernel_api::tool_names::BASH;
use serde_json::{Value, json};

/// 一次调用里 hook 产生的消息（排在 tool_result 前后）。
#[derive(Default)]
pub(crate) struct HookMessages {
    pub before: Vec<Message>,
    pub after: Vec<Message>,
    /// PreToolUse 的停止说明；只有调用执行了、或被 hook 拒绝时才交出。
    pub pre_stop: Vec<Message>,
    /// Fork: the tool itself asked to end the turn ([`rust_cli_kernel_api::tool::ToolCallOutput::stop_turn`]).
    pub stop_turn: bool,
    /// Fork: the call failed with the Host's automation create limit ([`ToolError::AutomationCreateLimit`]).
    pub automation_limit: bool,
    /// Fork: a PreToolUse hook asked to stop (`continue: false`), with its `stopReason`; an MCP App call is denied then
    /// (pipeline_authorize.rs, Node's `preventContinuation`).
    pub pre_stopped: Option<Option<String>>,
    /// Fork: the call is an MCP App call's authorization, which a stopping hook ends before the gate.
    pub app_call: bool,
    /// Fork (node_desktop): `before` goes to the front of `after`, so a PreToolUse context reaches the model after the
    /// tool result like Node's post-batch reminders; the call's outcome does not matter.
    pub pre_after_result: bool,
    /// Fork: the tool's call returned a result, error-shaped or not ([`ToolExecution::returned`]).
    pub returned: bool,
    /// Fork: the dispatches this call's hooks ran, in dispatch order (specs/fork-rust-agent-parity.md HK-UP-01);
    /// filled only under `hook_rows`, so the executor can report them around the call's result.
    pub dispatches: Vec<rust_cli_kernel_api::hooks::HookInvocation>,
}

impl HookMessages {
    pub(crate) fn finish(self, output: ToolOutput, keep_pre_stop: bool) -> ToolExecution {
        let (before, mut after) = if self.pre_after_result {
            let mut after = self.before;
            after.extend(self.after);
            (Vec::new(), after)
        } else {
            (self.before, self.after)
        };
        if keep_pre_stop {
            after.extend(self.pre_stop);
        }
        // 停止请求的来源：消息里有 `hook_stopped_continuation`，或（Fork）工具自己要求结束回合。
        let prevent_continuation = self.stop_turn
            || after.iter().any(|message| {
                matches!(message, Message::Attachment(a) if a.source == "hook_stopped_continuation")
            });
        ToolExecution {
            output,
            before,
            after,
            prevent_continuation,
            automation_limit: self.automation_limit,
            hook_invocations: self.dispatches,
            returned: self.returned,
        }
    }
}

/// 工具事件：带上会话当前的主模型（向会话 actor 取，prompt hook 的缺省模型经小模型槽位，model.md §6.1）。
pub(crate) async fn event(
    name: HookEventName,
    context: &ToolUseContext,
    payload: Value,
) -> HookEvent {
    let view = context.session_ops.view().await;
    let turn = view.as_ref().and_then(|view| view.turn_id.clone());
    let selection = view.and_then(|view| view.selection);
    HookEvent {
        context: HookContext {
            mode: Some(context.mode),
            agent: context.agent.clone(),
            agent_type: None,
            cwd: None,
            run: Some(context.run.clone()),
            selection,
            session_mode: None,
            node: NodeHookFields {
                turn,
                ..NodeHookFields::default()
            },
        },
        ..HookEvent::new(
            name,
            context.session.clone(),
            context.workspace.clone(),
            payload,
        )
    }
}

/// Fork: Node's `riskLevel` and `sideEffectScope` of the PreToolUse and PermissionRequest inputs
/// (`tool/executor/hook-flow.ts`; specs/fork-rust-hook-node-fields.md). Only the Node-compatible stdin reads them.
pub(crate) fn with_risk(event: &mut HookEvent, tool: &dyn Tool, input: &Value) {
    let (read_only, destructive) = (tool.is_read_only(input), tool.is_destructive(input));
    let node = &mut event.context.node;
    node.risk_level = Some(side_effect::risk_level(tool.name(), read_only, destructive).to_owned());
    node.side_effect_scope = match event.name {
        HookEventName::PermissionRequest => {
            Some(side_effect::permission_scope(tool.name()).to_owned())
        }
        _ => side_effect::declared_scope(tool.name()).map(str::to_owned),
    };
    // Node's permission decision uses the capability the tool resolves for the call: only Bash has one, and a
    // read-only command resolves to `low` and `none` (`resolveBashPermissionCapability`). PreToolUse reads the static
    // `entry.metadata` (`hook-flow.ts`) and keeps `high` and `system`.
    if event.name == HookEventName::PermissionRequest && tool.name() == BASH && read_only {
        node.risk_level = Some("low".to_owned());
        node.side_effect_scope = Some("none".to_owned());
    }
}

/// Fork: Node's PermissionRequest `reason` (`tool/executor/hook-flow.ts`): the text of the ask decision, or
/// `Tool <name> requires approval` when it has none. Only the Node-compatible stdin reads it. Node's `requestId` is set
/// by the caller (`Pipeline::ask`), which mints the interaction id before the hooks run
/// (specs/fork-rust-hook-request-id-artifact-refs.md).
pub(crate) fn with_reason(event: &mut HookEvent, tool: &dyn Tool, message: &str) {
    let reason = if message.is_empty() {
        format!("Tool {} requires approval", tool.name())
    } else {
        message.to_owned()
    };
    event.context.node.permission_reason = Some(reason);
}

/// Display kind of a result whose display only carries data for the PostToolUse hook (a backgrounded Bash result: its
/// output file, Node's `persistedOutputPath`). The pipeline drops it once the hook has run, so the App and the stored
/// result never see it. `outputPath` is the file.
pub const HOOK_ONLY_DISPLAY: &str = "hook_only";

/// Fork: Node's PostToolUse `artifactRefs` (`hook-flow.ts` `runPostToolUseHooks`, `result-serialization.ts`): the budget
/// artifact when the budget persisted the result (`artifact.path ?? artifact.uri`, here the `zcode-artifact://` URI),
/// else the first output path the result names, `persistedOutputPath`, `rawOutputPath`, `artifactPath` or `outputPath`
/// in that order. Rust's results are content blocks; only a display payload carries such a key (a Bash result whose
/// output went to a file, `outputPath`, or a backgrounded one, [`HOOK_ONLY_DISPLAY`]). Only the Node-compatible stdin
/// reads it.
pub(crate) fn with_artifact_refs(event: &mut HookEvent, output: &ToolOutput, budget: Option<&str>) {
    let named = [
        "persistedOutputPath",
        "rawOutputPath",
        "artifactPath",
        "outputPath",
    ]
    .iter()
    .find_map(|key| {
        output
            .display
            .get(key)
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
    });
    if let Some(path) = budget.or(named) {
        event.context.node.artifact_refs = vec![path.to_owned()];
    }
}

/// Removes a [`HOOK_ONLY_DISPLAY`] display from a settled result.
pub(crate) fn drop_hook_only_display(output: &mut ToolOutput) {
    if output.display["kind"] == HOOK_ONLY_DISPLAY {
        output.display = Value::Null;
    }
}

pub(crate) fn pre_tool_use(tool: &str, input: &Value, context: &ToolUseContext) -> Value {
    json!({"tool_name": tool, "tool_input": input, "tool_use_id": context.tool_use})
}

pub(crate) fn post_tool_use(
    tool: &str,
    input: &Value,
    output: &ToolOutput,
    context: &ToolUseContext,
) -> Value {
    // tool_response 是给模型的内容块（D3）。
    json!({
        "tool_name": tool,
        "tool_input": input,
        "tool_response": output.content,
        "tool_use_id": context.tool_use,
    })
}

pub(crate) fn post_tool_use_failure(
    tool: &str,
    input: &Value,
    error: &str,
    interrupted: bool,
    context: &ToolUseContext,
) -> Value {
    json!({
        "tool_name": tool,
        "tool_input": input,
        "tool_use_id": context.tool_use,
        "error": error,
        "is_interrupt": interrupted,
    })
}

/// PermissionRequest 的 payload；建议规则换成 `PermissionUpdate` 的形状。
pub(crate) fn permission_request(
    tool: &str,
    input: &Value,
    suggestions: &[PermissionRule],
) -> Value {
    let mut payload = json!({"tool_name": tool, "tool_input": input});
    if !suggestions.is_empty() {
        let rules: Vec<Value> = suggestions
            .iter()
            .map(|rule| match &rule.content {
                Some(content) => json!({"toolName": rule.tool, "ruleContent": content}),
                None => json!({"toolName": rule.tool}),
            })
            .collect();
        payload["permission_suggestions"] = json!([{
            "type": "addRules",
            "rules": rules,
            "behavior": "allow",
            "destination": "localSettings",
        }]);
    }
    payload
}

/// PostToolUse 的 `updatedToolOutput`：字符串换成文本，内容块数组原样，其他值转成 JSON 文本（D3）。
pub(crate) fn replace_output(output: &mut ToolOutput, value: Value) {
    output.content = match value {
        Value::String(text) => vec![ToolResultContent::Text { text }],
        Value::Array(_) => serde_json::from_value(value.clone()).unwrap_or_else(|_| {
            vec![ToolResultContent::Text {
                text: value.to_string(),
            }]
        }),
        other => vec![ToolResultContent::Text {
            text: other.to_string(),
        }],
    };
}

/// PreToolUse 的消息分到前后两处。
pub(crate) fn take_pre(messages: &mut HookMessages, outcome: &mut HookOutcome) {
    messages.before.append(&mut outcome.messages);
    messages.pre_stop.append(&mut outcome.after_result);
    if outcome.prevent_continuation {
        messages.pre_stopped = Some(outcome.stop_reason.clone());
    }
}
