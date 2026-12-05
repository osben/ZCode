//! 管线里的 hooks（docs/specs/rust-cli/hooks.md §6）：PreToolUse 与判决链的先后、PermissionRequest、
//! PostToolUse 的替换与消息、停止请求。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::env::{EnvPath, OperationContext, Origin, WorkspaceRef};
use rust_cli_kernel_api::hooks::{HookEvent, HookOutcome};
use rust_cli_kernel_api::ids::{
    EnvironmentId, Generation, MessageId, OperationId, RunId, SessionId,
};
use rust_cli_kernel_api::interaction::PermissionAnswer;
use rust_cli_kernel_api::message::{AttachmentMessage, Message};
use rust_cli_kernel_api::orchestration::{InteractionRequest, no_tool_start};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::testing::{
    ScriptedInteractions, UnusedEnvironment, controller_services, machine,
};
use rust_cli_kernel_api::tool::PromptContext;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::tests::StartCount;
use super::*;

/// 回显 `command` 的工具；schema 要求 `command` 是字符串。
struct Echo;

#[async_trait]
impl Tool for Echo {
    fn name(&self) -> &str {
        "Bash"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]})
    }
    fn description(&self, _context: &PromptContext) -> String {
        String::new()
    }
    /// Node's Bash classifies the command: `pwd` is read-only.
    fn is_read_only(&self, input: &Value) -> bool {
        input["command"] == "pwd"
    }
    async fn call(
        &self,
        input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            content: vec![ToolResultContent::Text {
                text: format!("ran {}", input["command"].as_str().unwrap_or_default()),
            }],
            is_error: false,
            // A result whose output went to a file names it, like Bash's `bash_output` display.
            display: input.get("outputPath").map_or(
                Value::Null,
                |path| json!({"kind": "bash_output", "outputPath": path}),
            ),
        })
    }
}

/// 判决链替身：`decide` 与 `check_rules` 都是固定值，并记录 decide 是否被调用。
struct Gate {
    decide: PermissionDecision,
    rules: Option<PermissionDecision>,
    decided: Mutex<u32>,
}

impl Gate {
    fn new(decide: PermissionDecision, rules: Option<PermissionDecision>) -> Arc<Self> {
        Arc::new(Self {
            decide,
            rules,
            decided: Mutex::new(0),
        })
    }
}

#[async_trait]
impl PermissionGate for Gate {
    async fn decide(&self, _t: &dyn Tool, _i: &Value, _c: &ToolUseContext) -> PermissionDecision {
        *self.decided.lock().unwrap() += 1;
        self.decide.clone()
    }
    async fn local_rules_committed(&self, _w: &WorkspaceRef) {}
    async fn check_rules(
        &self,
        _t: &dyn Tool,
        _i: &Value,
        _c: &ToolUseContext,
    ) -> Option<PermissionDecision> {
        self.rules.clone()
    }
}

/// 按事件名回答固定结果的 hooks，并记录收到的事件。
#[derive(Default)]
struct Hooks {
    outcomes: HashMap<HookEventName, HookOutcome>,
    seen: Mutex<Vec<HookEvent>>,
}

#[async_trait]
impl HookRunner for Hooks {
    async fn run(&self, event: HookEvent, _cancel: CancellationToken) -> HookOutcome {
        let outcome = self.outcomes.get(&event.name).cloned().unwrap_or_default();
        self.seen.lock().unwrap().push(event);
        outcome
    }
}

fn context(asked: Arc<ScriptedInteractions>) -> ToolUseContext {
    let env = Arc::new(UnusedEnvironment);
    ToolUseContext {
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/work"),
        },
        mode: PermissionMode::AcceptEdits,
        base_mode: PermissionMode::AcceptEdits,
        machine: machine(env.clone()),
        controller: controller_services(env),
        interactions: asked,
        session_ops: Arc::new(rust_cli_kernel_api::testing::NoSession),
        operation: OperationContext::new(
            EnvironmentId::new("local"),
            Generation::new("g1"),
            OperationId::new("op_1"),
            Origin::Agent {
                session: SessionId::new("sess_1"),
                run: RunId::new("run_1"),
            },
        ),
        ..rust_cli_kernel_api::testing::tool_use_context()
    }
}

fn note(source: &str, text: &str) -> Message {
    Message::Attachment(AttachmentMessage {
        id: MessageId::new(text),
        source: source.to_owned(),
        text: text.to_owned(),
        data: Value::Null,
    })
}

struct Ran {
    execution: ToolExecution,
    asked: Vec<String>,
    decided: u32,
    events: Vec<HookEvent>,
}

async fn run(gate: Arc<Gate>, outcomes: &[(HookEventName, HookOutcome)]) -> Ran {
    run_ordered(gate, outcomes, false).await
}

async fn run_ordered(
    gate: Arc<Gate>,
    outcomes: &[(HookEventName, HookOutcome)],
    node_hooks: bool,
) -> Ran {
    let hooks = Arc::new(Hooks {
        outcomes: outcomes.iter().cloned().collect(),
        ..Hooks::default()
    });
    let asked = Arc::new(ScriptedInteractions::allowing());
    let pipeline = Pipeline::new(gate.clone(), hooks.clone()).with_node_hooks(node_hooks);
    let (progress, _updates) = mpsc::channel(4);
    let execution = pipeline
        .execute(
            Arc::new(Echo),
            json!({"command": "ls"}),
            context(asked.clone()),
            progress,
            no_tool_start(),
        )
        .await;
    let events = hooks.seen.lock().unwrap().drain(..).collect();
    let decided = *gate.decided.lock().unwrap();
    let asked = asked
        .asked()
        .into_iter()
        .filter_map(|request| match request {
            InteractionRequest::Permission { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    Ran {
        execution,
        asked,
        decided,
        events,
    }
}

fn text(output: &ToolOutput) -> String {
    match &output.content[0] {
        ToolResultContent::Text { text } => text.clone(),
        other => panic!("{other:?}"),
    }
}

fn ask_gate() -> Arc<Gate> {
    Gate::new(PermissionDecision::ask("chain asks", Vec::new()), None)
}

fn pre(
    decision: Option<PermissionDecision>,
    updated: Option<Value>,
) -> (HookEventName, HookOutcome) {
    (
        HookEventName::PreToolUse,
        HookOutcome {
            decision,
            updated_input: updated,
            ..HookOutcome::default()
        },
    )
}

#[tokio::test]
async fn hook_allow_skips_the_prompt_unless_rules_say_otherwise() {
    let allow = Some(PermissionDecision::Allow {
        updated_input: None,
    });
    let ran = run(
        ask_gate(),
        &[pre(allow.clone(), Some(json!({"command": "pwd"})))],
    )
    .await;
    assert_eq!(text(&ran.execution.output), "ran pwd");
    assert!(ran.asked.is_empty() && ran.decided == 0);
    // deny 规则仍然生效。
    let denied = Gate::new(
        PermissionDecision::Passthrough,
        Some(PermissionDecision::Deny {
            message: "rule says no".to_owned(),
        }),
    );
    let ran = run(denied, &[pre(allow.clone(), None)]).await;
    assert_eq!(text(&ran.execution.output), "rule says no");
    // ask 规则：走完整判决链。
    let rule_ask = Gate::new(
        PermissionDecision::ask("chain asks", Vec::new()),
        Some(PermissionDecision::ask("rule", Vec::new())),
    );
    let ran = run(rule_ask, &[pre(allow, None)]).await;
    assert_eq!(
        (ran.decided, ran.asked.as_slice()),
        (1, ["chain asks".to_owned()].as_slice())
    );
}

#[tokio::test]
async fn hook_ask_and_deny() {
    let ask = Some(PermissionDecision::ask("hook asks", Vec::new()));
    let ran = run(ask_gate(), &[pre(ask, None)]).await;
    assert_eq!(ran.asked, ["hook asks"]);
    assert_eq!(ran.decided, 0);
    let deny = Some(PermissionDecision::Deny {
        message: "PreToolUse:Bash hook error: [g]: no".to_owned(),
    });
    let ran = run(ask_gate(), &[pre(deny, None)]).await;
    assert!(ran.execution.output.is_error);
    assert_eq!(
        text(&ran.execution.output),
        "PreToolUse:Bash hook error: [g]: no"
    );
    // 没有决定：完整判决链，passthrough 的 updatedInput 生效。
    let ran = run(ask_gate(), &[pre(None, Some(json!({"command": "whoami"})))]).await;
    assert_eq!(
        (ran.decided, text(&ran.execution.output).as_str()),
        (1, "ran whoami")
    );
}

#[tokio::test]
async fn invalid_updated_input_is_denied() {
    let ran = run(ask_gate(), &[pre(None, Some(json!({"command": 1})))]).await;
    assert!(text(&ran.execution.output).starts_with(
        "PreToolUse hook for Bash returned updatedInput that failed schema validation: "
    ));
}

#[tokio::test]
async fn permission_request_hooks_answer_before_the_user() {
    let allow = (
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Allow {
                updated_input: None,
            }),
            updated_input: Some(json!({"command": "id"})),
            ..HookOutcome::default()
        },
    );
    let ran = run(ask_gate(), &[allow]).await;
    assert_eq!(text(&ran.execution.output), "ran id");
    assert!(ran.asked.is_empty());
    let deny = (
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Deny {
                message: "Permission denied by hook".to_owned(),
            }),
            ..HookOutcome::default()
        },
    );
    let ran = run(ask_gate(), &[deny]).await;
    assert_eq!(text(&ran.execution.output), "Permission denied by hook");
    let names: Vec<_> = ran.events.iter().map(|e| e.name).collect();
    assert_eq!(
        names,
        [HookEventName::PreToolUse, HookEventName::PermissionRequest]
    );
    assert_eq!(
        ran.events[1].payload,
        json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})
    );
}

#[tokio::test]
async fn hook_messages_and_stops_surround_the_result() {
    let allow_gate = Gate::new(
        PermissionDecision::Allow {
            updated_input: None,
        },
        None,
    );
    let pre_outcome = HookOutcome {
        messages: vec![note("hook_additional_context", "pre ctx")],
        after_result: vec![note("hook_stopped_continuation", "pre stop")],
        prevent_continuation: true,
        ..HookOutcome::default()
    };
    let post_outcome = HookOutcome {
        messages: vec![note("hook_additional_context", "post ctx")],
        updated_tool_output: Some(json!("rewritten")),
        ..HookOutcome::default()
    };
    let ran = run(
        allow_gate,
        &[
            (HookEventName::PreToolUse, pre_outcome),
            (HookEventName::PostToolUse, post_outcome),
        ],
    )
    .await;
    assert_eq!(text(&ran.execution.output), "rewritten");
    assert_eq!(ids(&ran.execution.before), ["pre ctx"]);
    assert_eq!(ids(&ran.execution.after), ["post ctx", "pre stop"]);
    assert!(ran.execution.prevent_continuation);
    // 公共字段：模式与运行。
    let context = &ran.events[0].context;
    assert_eq!(context.mode, Some(PermissionMode::AcceptEdits));
    assert_eq!(context.run.as_ref().map(RunId::as_str), Some("run_1"));
    assert_eq!(
        ran.events[1].payload["tool_response"],
        json!([{"type": "text", "text": "ran ls"}])
    );
}

fn ids(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|m| m.id().as_str().to_owned())
        .collect()
}

fn context_outcome(text: &str) -> HookOutcome {
    HookOutcome {
        messages: vec![note("hook_additional_context", text)],
        ..HookOutcome::default()
    }
}

/// Fork: Node delivers tool hook contexts after the tool result, PreToolUse before PostToolUse
/// (specs/fork-rust-agent-parity.md "Tool hook context after the tool result").
#[tokio::test]
async fn under_node_hooks_the_pre_tool_context_follows_the_result() {
    let allow_gate = Gate::new(
        PermissionDecision::Allow {
            updated_input: None,
        },
        None,
    );
    let pre_outcome = HookOutcome {
        after_result: vec![note("hook_stopped_continuation", "pre stop")],
        prevent_continuation: true,
        ..context_outcome("pre ctx")
    };
    let ran = run_ordered(
        allow_gate,
        &[
            (HookEventName::PreToolUse, pre_outcome),
            (HookEventName::PostToolUse, context_outcome("post ctx")),
        ],
        true,
    )
    .await;
    assert_eq!(text(&ran.execution.output), "ran ls");
    assert!(ran.execution.before.is_empty());
    assert_eq!(
        ids(&ran.execution.after),
        ["pre ctx", "post ctx", "pre stop"]
    );
    assert!(ran.execution.prevent_continuation);
}

/// Fork: a refused call keeps its PreToolUse context after the refusal: a hook deny, an `updatedInput` that fails the
/// schema, and a permission deny (E2E HK-EF-01).
#[tokio::test]
async fn under_node_hooks_a_refused_call_keeps_its_pre_tool_context_after_the_result() {
    let allow_gate = || {
        Gate::new(
            PermissionDecision::Allow {
                updated_input: None,
            },
            None,
        )
    };
    let denied = HookOutcome {
        decision: Some(PermissionDecision::Deny {
            message: "hook says no".to_owned(),
        }),
        ..context_outcome("deny ctx")
    };
    let invalid = HookOutcome {
        updated_input: Some(json!({"command": 7})),
        ..context_outcome("invalid ctx")
    };
    let chain_deny = Gate::new(
        PermissionDecision::Deny {
            message: "chain says no".to_owned(),
        },
        None,
    );
    for (gate, outcome, context) in [
        (allow_gate(), denied, "deny ctx"),
        (allow_gate(), invalid, "invalid ctx"),
        (chain_deny, context_outcome("chain ctx"), "chain ctx"),
    ] {
        let ran = run_ordered(gate, &[(HookEventName::PreToolUse, outcome)], true).await;
        assert!(ran.execution.output.is_error, "{context}");
        assert!(ran.execution.before.is_empty(), "{context}");
        assert_eq!(ids(&ran.execution.after), [context]);
    }
}

#[tokio::test]
async fn non_hook_rejections_drop_the_pre_tool_stop() {
    let deny_gate = Gate::new(
        PermissionDecision::Deny {
            message: "chain says no".to_owned(),
        },
        None,
    );
    let pre_outcome = HookOutcome {
        after_result: vec![note("hook_stopped_continuation", "pre stop")],
        prevent_continuation: true,
        ..HookOutcome::default()
    };
    let ran = run(deny_gate, &[(HookEventName::PreToolUse, pre_outcome)]).await;
    assert_eq!(text(&ran.execution.output), "chain says no");
    assert!(ran.execution.after.is_empty() && !ran.execution.prevent_continuation);
}

/// Node `processHookOutput` + `call-runner.ts`: a PreToolUse `continue: false` refuses the call. The fold hands the
/// pipeline a deny with the stop, so the tool handler (`Echo`, which answers `ran <command>`) is never invoked.
#[tokio::test]
async fn a_pre_tool_use_stop_refuses_before_the_tool_runs() {
    let allow_gate = Gate::new(
        PermissionDecision::Allow {
            updated_input: None,
        },
        None,
    );
    let pre_outcome = HookOutcome {
        decision: Some(PermissionDecision::Deny {
            message: "frozen".to_owned(),
        }),
        after_result: vec![note("hook_stopped_continuation", "pre stop")],
        prevent_continuation: true,
        ..HookOutcome::default()
    };
    let ran = run(allow_gate, &[(HookEventName::PreToolUse, pre_outcome)]).await;
    assert_eq!(text(&ran.execution.output), "frozen");
    assert_eq!(ids(&ran.execution.after), ["pre stop"]);
    assert!(ran.execution.prevent_continuation);
}

/// 修复线 F20：guarded 的危险命令只批准这一次（Node user-once）：PermissionRequest hook 不能替用户批准，
/// 不跑这个事件，直接问用户。工作线 F137：判决链的询问带 `once`（以前是单独的 `ask_once`）。
#[tokio::test]
async fn ask_once_questions_skip_permission_request_hooks() {
    let allow = (
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Allow {
                updated_input: None,
            }),
            ..HookOutcome::default()
        },
    );
    let gate = Gate::new(
        PermissionDecision::Ask {
            message: "Dangerous command requires your approval for this execution".to_owned(),
            suggestions: Vec::new(),
            once: true,
            independent: false,
            always_ask: false,
        },
        None,
    );
    let ran = run(gate, &[allow]).await;
    assert_eq!(
        ran.asked,
        ["Dangerous command requires your approval for this execution"]
    );
    let names: Vec<_> = ran.events.iter().map(|e| e.name).collect();
    assert!(
        !names.contains(&HookEventName::PermissionRequest),
        "{names:?}"
    );
}

/// An independent ask (Plan mode's MCP ask, Node `optionsPolicy: "no-always-allow"` without `user-once`) still runs
/// PermissionRequest hooks, and a hook may answer it before the user (Node `permission-flow.ts` `runHooks`).
#[tokio::test]
async fn an_independent_ask_runs_permission_request_hooks() {
    let allow = (
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Allow {
                updated_input: None,
            }),
            ..HookOutcome::default()
        },
    );
    let gate = Gate::new(
        PermissionDecision::Ask {
            message: "Plan mode requires approval".to_owned(),
            suggestions: Vec::new(),
            once: false,
            independent: true,
            always_ask: false,
        },
        None,
    );
    let ran = run(gate, &[allow]).await;
    assert!(ran.asked.is_empty(), "{:?}", ran.asked);
    assert_eq!(text(&ran.execution.output), "ran ls");
    let names: Vec<_> = ran.events.iter().map(|e| e.name).collect();
    assert!(
        names.contains(&HookEventName::PermissionRequest),
        "{names:?}"
    );
}

/// A tool whose call alone was stopped (`ToolError::Stopped`, a foreground subagent stopped by the user).
struct StoppedTool;

#[async_trait]
impl Tool for StoppedTool {
    fn name(&self) -> &str {
        "Agent"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn description(&self, _context: &PromptContext) -> String {
        String::new()
    }
    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Stopped {
            message: "Subagent was stopped by user".to_owned(),
            display: json!({"agent": {"agentId": "agent_1", "status": "killed"}}),
        })
    }
}

/// Codex review of #418 @dc4b08512 (1): a stopped call runs the failure hooks as an interrupt (Node `isInterrupt`), never
/// PostToolUse (whose `updatedToolOutput` could rewrite it), reaches the model as its own message and keeps its display.
#[tokio::test]
async fn a_stopped_call_is_an_interrupted_failure_that_keeps_its_display() {
    let hooks = Arc::new(Hooks::default());
    let pipeline = Pipeline::new(
        Gate::new(
            PermissionDecision::Allow {
                updated_input: None,
            },
            None,
        ),
        hooks.clone(),
    );
    let (progress, _updates) = mpsc::channel(4);
    let execution = pipeline
        .execute(
            Arc::new(StoppedTool),
            json!({}),
            context(Arc::new(ScriptedInteractions::allowing())),
            progress,
            no_tool_start(),
        )
        .await;
    let output = &execution.output;
    assert!(output.is_error);
    assert_eq!(text(output), "Subagent was stopped by user");
    assert_eq!(output.display["agent"]["status"], "killed");
    let events = hooks.seen.lock().unwrap().clone();
    assert!(
        events
            .iter()
            .all(|event| event.name != HookEventName::PostToolUse),
        "{events:?}"
    );
    let failure = events
        .iter()
        .find(|event| event.name == HookEventName::PostToolUseFailure)
        .expect("the failure hook ran");
    assert_eq!(failure.payload["is_interrupt"], true);
    assert_eq!(failure.payload["error"], "Subagent was stopped by user");
}

/// Fork: under Node hooks the PermissionRequest input names the call (Node `toolCallId` / `tool_use_id`); the
/// Claude Code input keeps it out (`permission_request_hooks_answer_before_the_user`).
#[tokio::test]
async fn under_node_hooks_the_permission_request_names_the_tool_call() {
    let deny = (
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Deny {
                message: "Permission denied by hook".to_owned(),
            }),
            ..HookOutcome::default()
        },
    );
    let ran = run_ordered(ask_gate(), std::slice::from_ref(&deny), true).await;
    assert_eq!(ran.events[1].name, HookEventName::PermissionRequest);
    let id = &ran.events[0].payload["tool_use_id"];
    assert!(id.is_string(), "{id:?}");
    assert_eq!(&ran.events[1].payload["tool_use_id"], id);
    let claude = run_ordered(ask_gate(), &[deny], false).await;
    assert_eq!(claude.events[1].name, HookEventName::PermissionRequest);
    assert!(claude.events[1].payload.get("tool_use_id").is_none());
}

/// Fork: under Node hooks the PermissionRequest event carries Node's `reason` (the ask decision's text, else
/// `Tool <name> requires approval`); the Claude Code path leaves it off. Node's `requestId` has no Rust source when
/// the hooks run, so no event carries one (specs/fork-rust-hook-blocked-prompt-inputs.md).
#[tokio::test]
async fn under_node_hooks_the_permission_request_carries_the_reason() {
    for node_hooks in [true, false] {
        let ran = run_ordered(ask_gate(), &[], node_hooks).await;
        let event = ran
            .events
            .iter()
            .find(|event| event.name == HookEventName::PermissionRequest)
            .expect("the permission hook ran");
        let reason = event.context.node.permission_reason.as_deref();
        assert_eq!(reason, node_hooks.then_some("chain asks"));
        assert!(event.payload.get("requestId").is_none());
    }
    let empty = Gate::new(PermissionDecision::ask("", Vec::new()), None);
    let ran = run_ordered(empty, &[], true).await;
    let event = ran
        .events
        .iter()
        .find(|event| event.name == HookEventName::PermissionRequest)
        .expect("the permission hook ran");
    assert_eq!(
        event.context.node.permission_reason.as_deref(),
        Some("Tool Bash requires approval")
    );
}

/// Fork: Node's PermissionRequest `requestId` is the id of the ask the App later answers. With an id source the
/// pipeline mints it before the hooks run, hands it to them, and presets the same id on the request; a once-only
/// ask (no hooks), a pipeline without the source and the Claude Code path carry none.
#[tokio::test]
async fn the_permission_request_hook_sees_the_id_of_the_ask_it_precedes() {
    use rust_cli_kernel_api::testing::SequentialIds;
    for (node_hooks, with_ids) in [(true, true), (true, false), (false, true)] {
        let hooks = Arc::new(Hooks::default());
        let asked = Arc::new(ScriptedInteractions::allowing());
        let mut pipeline = Pipeline::new(ask_gate(), hooks.clone()).with_node_hooks(node_hooks);
        if with_ids {
            pipeline = pipeline.with_interaction_ids(Arc::new(SequentialIds::default()));
        }
        let (progress, _updates) = mpsc::channel(4);
        pipeline
            .execute(
                Arc::new(Echo),
                json!({"command": "ls"}),
                context(asked.clone()),
                progress,
                no_tool_start(),
            )
            .await;
        let seen = hooks.seen.lock().unwrap().clone();
        let event = seen
            .iter()
            .find(|event| event.name == HookEventName::PermissionRequest)
            .expect("the permission hook ran");
        let preset = asked.asked().into_iter().find_map(|request| match request {
            InteractionRequest::Permission { interaction, .. } => Some(interaction),
            _ => None,
        });
        if node_hooks && with_ids {
            let id = event.context.node.request_id.clone().expect("a request id");
            assert_eq!(preset.flatten().map(|id| id.as_str().to_owned()), Some(id));
        } else {
            assert_eq!(event.context.node.request_id, None);
            assert_eq!(preset, Some(None));
        }
    }
}

/// Fork: under Node hooks the PostToolUse event carries Node's `artifactRefs` when the result names an output file
/// (`findArtifactPath`); a result without one, and the Claude Code path, carry none.
#[tokio::test]
async fn under_node_hooks_the_post_tool_use_names_the_output_file() {
    for (node_hooks, input) in [
        (true, json!({"command": "ls", "outputPath": "/tmp/out.txt"})),
        (true, json!({"command": "ls"})),
        (
            false,
            json!({"command": "ls", "outputPath": "/tmp/out.txt"}),
        ),
    ] {
        let hooks = Arc::new(Hooks::default());
        let asked = Arc::new(ScriptedInteractions::allowing());
        let gate = Gate::new(
            PermissionDecision::Allow {
                updated_input: None,
            },
            None,
        );
        let pipeline = Pipeline::new(gate, hooks.clone()).with_node_hooks(node_hooks);
        let (progress, _updates) = mpsc::channel(4);
        let expected = node_hooks
            .then(|| input["outputPath"].as_str().map(str::to_owned))
            .flatten();
        pipeline
            .execute(
                Arc::new(Echo),
                input,
                context(asked),
                progress,
                no_tool_start(),
            )
            .await;
        let seen = hooks.seen.lock().unwrap().clone();
        let post = seen
            .iter()
            .find(|event| event.name == HookEventName::PostToolUse)
            .expect("the post hook ran");
        assert_eq!(
            post.context.node.artifact_refs,
            expected.into_iter().collect::<Vec<_>>()
        );
    }
}

/// The context with a working artifact store (the default one refuses every write).
fn stored(context: ToolUseContext) -> ToolUseContext {
    ToolUseContext {
        artifacts: Arc::new(rust_cli_kernel_api::testing::MemoryArtifacts::default()),
        ..context
    }
}

/// A tool with a 100-character result budget.
struct Heavy {
    len: usize,
    display: Value,
}

#[async_trait]
impl Tool for Heavy {
    fn name(&self) -> &str {
        "Grep"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn description(&self, _context: &PromptContext) -> String {
        String::new()
    }
    fn max_result_size_chars(&self) -> Option<usize> {
        Some(100)
    }
    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            content: vec![ToolResultContent::Text {
                text: "x".repeat(self.len),
            }],
            is_error: false,
            display: self.display.clone(),
        })
    }
}

/// Fork: Node serializes the result before PostToolUse and hands the hook the budget artifact (`artifactRefs`).
/// Under Node hooks the budget runs first: the hook names the artifact the model's preview points at and still sees
/// the raw output. The Claude Code path names nothing, and its result is budgeted as before.
#[tokio::test]
async fn under_node_hooks_the_post_tool_use_names_the_budget_artifact() {
    for node_hooks in [true, false] {
        let hooks = Arc::new(Hooks::default());
        let asked = Arc::new(ScriptedInteractions::allowing());
        let pipeline = Pipeline::new(
            Gate::new(
                PermissionDecision::Allow {
                    updated_input: None,
                },
                None,
            ),
            hooks.clone(),
        )
        .with_node_hooks(node_hooks);
        let (progress, _updates) = mpsc::channel(4);
        let execution = pipeline
            .execute(
                Arc::new(Heavy {
                    len: 500,
                    display: Value::Null,
                }),
                json!({}),
                stored(context(asked)),
                progress,
                no_tool_start(),
            )
            .await;
        let seen = hooks.seen.lock().unwrap().clone();
        let post = seen
            .iter()
            .find(|event| event.name == HookEventName::PostToolUse)
            .expect("the post hook ran");
        let shown = text(&execution.output);
        assert!(shown.starts_with("<persisted-output>"), "{shown}");
        // The hook still gets the raw output.
        assert_eq!(
            post.payload["tool_response"][0]["text"]
                .as_str()
                .map(str::len),
            Some(500)
        );
        if node_hooks {
            let [artifact] = post.context.node.artifact_refs.as_slice() else {
                panic!("one artifact ref");
            };
            assert!(artifact.starts_with("zcode-artifact://"), "{artifact}");
            assert!(shown.contains(artifact.as_str()), "{shown}");
        } else {
            assert!(post.context.node.artifact_refs.is_empty());
        }
    }
}

/// Fork: a backgrounded Bash result names its output file for the hook in a hook-only display (Node's
/// `persistedOutputPath` of a backgrounded task). The pipeline drops that display after the hook, .
#[tokio::test]
async fn a_hook_only_display_reaches_the_hook_and_not_the_result() {
    let hooks = Arc::new(Hooks::default());
    let asked = Arc::new(ScriptedInteractions::allowing());
    let pipeline = Pipeline::new(
        Gate::new(
            PermissionDecision::Allow {
                updated_input: None,
            },
            None,
        ),
        hooks.clone(),
    )
    .with_node_hooks(true);
    let (progress, _updates) = mpsc::channel(4);
    let execution = pipeline
        .execute(
            Arc::new(Heavy {
                len: 5,
                display: json!({"kind": crate::pipeline_hooks::HOOK_ONLY_DISPLAY, "outputPath": "/t/b.output"}),
            }),
            json!({}),
            stored(context(asked)),
            progress,
            no_tool_start(),
        )
        .await;
    let seen = hooks.seen.lock().unwrap().clone();
    let post = seen
        .iter()
        .find(|event| event.name == HookEventName::PostToolUse)
        .expect("the post hook ran");
    assert_eq!(post.context.node.artifact_refs, ["/t/b.output"]);
    assert_eq!(text(&execution.output), "xxxxx");
    assert_eq!(execution.output.display, Value::Null);
}

/// Fork: under Node hooks the failure input carries Node's `error_details` (`{message, type}`, the CoreError type);
/// the Claude Code input has only `error` (specs/fork-rust-agent-parity.md "Command hook stdin").
#[tokio::test]
async fn under_node_hooks_a_failure_names_its_error_type() {
    // Node passes the raw `error.message` (`hook-flow.ts` `runPostToolUseFailureHooks`, `configured-runner-input.ts`);
    // the model still gets the trimmed, length-limited text.
    let long = format!("  {}  ", "x".repeat(12_000));
    let failures = [
        (
            ToolError::Stopped {
                message: "stopped".to_owned(),
                display: Value::Null,
            },
            "tool_cancelled",
            "stopped".to_owned(),
        ),
        // A cancel carries the tool's own message (Node `cancellation.userVisibleMessage`, `executor/timeout.ts`;
        // `Failing` is named Agent, core `tool/handlers/agent.ts`).
        (
            ToolError::Cancelled,
            "tool_cancelled",
            "Agent was cancelled before the subagent returned findings or background launch completed".to_owned(),
        ),
        (
            ToolError::InvalidInput {
                message: "bad".to_owned(),
            },
            "invalid_input",
            "bad".to_owned(),
        ),
        (
            ToolError::Failed {
                message: "boom".to_owned(),
            },
            "tool_execution_failed",
            "boom".to_owned(),
        ),
        (
            ToolError::Failed {
                message: long.clone(),
            },
            "tool_execution_failed",
            long.clone(),
        ),
    ];
    for (failure, kind, message) in failures {
        for node_hooks in [true, false] {
            let hooks = Arc::new(Hooks::default());
            let pipeline = Pipeline::new(
                Gate::new(
                    PermissionDecision::Allow {
                        updated_input: None,
                    },
                    None,
                ),
                hooks.clone(),
            )
            .with_node_hooks(node_hooks);
            let (progress, _updates) = mpsc::channel(4);
            let tool = Arc::new(Failing(Mutex::new(Some(failure.clone()))));
            let executed = pipeline
                .execute(
                    tool,
                    json!({}),
                    context(Arc::new(ScriptedInteractions::allowing())),
                    progress,
                    no_tool_start(),
                )
                .await;
            let events = hooks.seen.lock().unwrap().clone();
            let payload = &events
                .iter()
                .find(|event| event.name == HookEventName::PostToolUseFailure)
                .expect("the failure hook ran")
                .payload;
            if node_hooks {
                assert_eq!(payload["error_details"]["type"], kind);
                assert_eq!(payload["error_details"]["message"], message.as_str());
                assert_eq!(payload["error"], message.as_str());
            } else {
                assert!(payload.get("error_details").is_none(), "{payload}");
            }
            if message == long {
                // The model's text is limited either way.
                let text = serde_json::to_string(&executed.output.content).unwrap();
                assert!(text.contains("characters truncated"), "{node_hooks}");
                if !node_hooks {
                    assert_ne!(payload["error"], message.as_str());
                }
            }
        }
    }
}

/// Fork: a cancelled tool Node has no handler for sends Node's fallback, `Tool execution cancelled`
/// (`executor/timeout.ts`).
#[tokio::test]
async fn under_node_hooks_a_cancel_without_a_tool_message_sends_the_fallback() {
    let hooks = Arc::new(Hooks::default());
    let pipeline = Pipeline::new(
        Gate::new(
            PermissionDecision::Allow {
                updated_input: None,
            },
            None,
        ),
        hooks.clone(),
    )
    .with_node_hooks(true);
    let (progress, _updates) = mpsc::channel(4);
    pipeline
        .execute(
            Arc::new(Unnamed(Failing(Mutex::new(Some(ToolError::Cancelled))))),
            json!({}),
            context(Arc::new(ScriptedInteractions::allowing())),
            progress,
            no_tool_start(),
        )
        .await;
    let events = hooks.seen.lock().unwrap().clone();
    let payload = &events
        .iter()
        .find(|event| event.name == HookEventName::PostToolUseFailure)
        .expect("the failure hook ran")
        .payload;
    assert_eq!(payload["error"], "Tool execution cancelled");
    assert_eq!(
        payload["error_details"]["message"],
        "Tool execution cancelled"
    );
}

/// [`Failing`] under a name Node has no handler for.
struct Unnamed(Failing);

#[async_trait]
impl Tool for Unnamed {
    fn name(&self) -> &str {
        "Monitor"
    }
    fn input_schema(&self) -> Value {
        self.0.input_schema()
    }
    fn description(&self, context: &PromptContext) -> String {
        self.0.description(context)
    }
    async fn call(
        &self,
        input: Value,
        context: ToolUseContext,
        progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        self.0.call(input, context, progress).await
    }
}

/// A tool that fails once with the given error.
struct Failing(Mutex<Option<ToolError>>);

#[async_trait]
impl Tool for Failing {
    fn name(&self) -> &str {
        "Agent"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn description(&self, _context: &PromptContext) -> String {
        String::new()
    }
    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Err(self.0.lock().unwrap().take().expect("called once"))
    }
}

// Fork: under `hook_rows` the execution carries its dispatches back (specs/fork-rust-agent-parity.md HK-UP-01): each
// tool event's runs travel in `ToolExecution::hook_invocations`, in dispatch order, with the call's id and tool
// name; without the switch the execution carries none.

fn dispatch_outcome(id: &str) -> HookOutcome {
    HookOutcome {
        invocation: Some(id.to_owned()),
        runs: vec![rust_cli_kernel_api::hooks::HookRunRecord {
            run: "run_1".to_owned(),
            index: 0,
            outcome: rust_cli_kernel_api::hooks::HookRunOutcome::Success,
            block_reason: None,
            error_message: None,
            stderr_preview: None,
            stdout_preview: None,
            started_at_ms: 10,
            duration_ms: 5,
            source_kind: rust_cli_kernel_api::hooks::HookSourceKind::User,
            plugin_name: None,
            display: "node block.js".to_owned(),
        }],
        ..HookOutcome::default()
    }
}

async fn run_rows(
    gate: Arc<Gate>,
    outcomes: &[(HookEventName, HookOutcome)],
    hook_rows: bool,
) -> Ran {
    let hooks = Arc::new(Hooks {
        outcomes: outcomes.iter().cloned().collect(),
        ..Hooks::default()
    });
    let asked = Arc::new(ScriptedInteractions::allowing());
    let pipeline = Pipeline::new(gate.clone(), hooks.clone()).with_hook_rows(hook_rows);
    let (progress, _updates) = mpsc::channel(4);
    let execution = pipeline
        .execute(
            Arc::new(Echo),
            json!({"command": "ls"}),
            context(asked.clone()),
            progress,
            no_tool_start(),
        )
        .await;
    let events = hooks.seen.lock().unwrap().drain(..).collect();
    let decided = *gate.decided.lock().unwrap();
    Ran {
        execution,
        asked: Vec::new(),
        decided,
        events,
    }
}

/// An independent ask runs the PermissionRequest hooks before the user answers, so one call reports its PreToolUse,
/// PermissionRequest and PostToolUse dispatches, in that order.
#[tokio::test]
async fn under_hook_rows_the_execution_carries_its_dispatches() {
    let gate = Gate::new(
        PermissionDecision::Ask {
            message: "Plan mode requires approval".to_owned(),
            suggestions: Vec::new(),
            once: false,
            independent: true,
            always_ask: false,
        },
        None,
    );
    let allow = (
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Allow {
                updated_input: None,
            }),
            invocation: Some("inv_perm".to_owned()),
            runs: dispatch_outcome("inv_perm").runs,
            ..HookOutcome::default()
        },
    );
    let ran = run_rows(
        gate.clone(),
        &[
            (HookEventName::PreToolUse, dispatch_outcome("inv_pre")),
            allow,
            (HookEventName::PostToolUse, dispatch_outcome("inv_post")),
        ],
        true,
    )
    .await;
    let ids: Vec<&str> = ran
        .execution
        .hook_invocations
        .iter()
        .map(|invocation| invocation.id.as_str())
        .collect();
    assert_eq!(ids, ["inv_pre", "inv_perm", "inv_post"]);
    for invocation in &ran.execution.hook_invocations {
        assert_eq!(
            invocation.tool_use,
            Some(rust_cli_kernel_api::ids::ToolUseId::new("toolu_1"))
        );
        assert_eq!(invocation.tool_name.as_deref(), Some("Bash"));
        assert_eq!(invocation.runs.len(), 1);
        assert_eq!(invocation.runs[0].run, "run_1");
    }
}

/// Without the switch the execution carries no dispatch, whatever its hooks returned.
#[tokio::test]
async fn without_the_switch_the_execution_carries_no_dispatch() {
    let gate = Gate::new(
        PermissionDecision::Allow {
            updated_input: None,
        },
        None,
    );
    let ran = run_rows(
        gate,
        &[
            (HookEventName::PreToolUse, dispatch_outcome("inv_pre")),
            (HookEventName::PostToolUse, dispatch_outcome("inv_post")),
        ],
        false,
    )
    .await;
    assert!(ran.execution.hook_invocations.is_empty());
}

/// Node `call-runner.ts`: `ToolCallStarted` follows the hooks and the permission check, so a PreToolUse refusal
/// signals no start, and the handler does not run.
#[tokio::test]
async fn a_hook_refused_call_never_signals_its_start() {
    let starts = Arc::new(StartCount::default());
    let gate = Gate::new(
        PermissionDecision::Allow {
            updated_input: None,
        },
        None,
    );
    let refused = HookOutcome {
        decision: Some(PermissionDecision::Deny {
            message: "frozen".to_owned(),
        }),
        prevent_continuation: true,
        ..HookOutcome::default()
    };
    let hooks = Arc::new(Hooks {
        outcomes: HashMap::from([(HookEventName::PreToolUse, refused)]),
        ..Hooks::default()
    });
    let asked = Arc::new(ScriptedInteractions::allowing());
    let pipeline = Pipeline::new(gate, hooks);
    let (progress, _updates) = mpsc::channel(4);
    let execution = pipeline
        .execute(
            Arc::new(Echo),
            json!({"command": "ls"}),
            context(asked),
            progress,
            starts.clone(),
        )
        .await;
    assert_eq!(text(&execution.output), "frozen");
    assert_eq!(starts.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// A tool whose own check always asks (`PermissionDecision::always_ask`); counts the calls that ran.
struct AlwaysAskTool {
    ran: Arc<Mutex<u32>>,
}

#[async_trait]
impl Tool for AlwaysAskTool {
    fn name(&self) -> &str {
        "AlwaysAskTool"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn description(&self, _context: &PromptContext) -> String {
        String::new()
    }
    async fn check_permissions(
        &self,
        _input: &Value,
        _context: &ToolUseContext,
    ) -> PermissionDecision {
        PermissionDecision::always_ask("Confirm the always-ask tool", Vec::new(), false)
    }
    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        *self.ran.lock().unwrap() += 1;
        Ok(ToolOutput {
            content: vec![ToolResultContent::Text {
                text: "ran".to_owned(),
            }],
            is_error: false,
            display: Value::Null,
        })
    }
}

/// Runs [`AlwaysAskTool`] through the real `rust_cli_policy::PolicyGate` in bypassPermissions, with a PreToolUse allow
/// hook, answering the permission prompt with `answer`. Returns the execution, the prompts asked and the calls that ran.
async fn run_always_ask(answer: PermissionAnswer) -> (ToolExecution, Vec<String>, u32) {
    let ran = Arc::new(Mutex::new(0));
    let hooks = Arc::new(Hooks {
        outcomes: [pre(
            Some(PermissionDecision::Allow {
                updated_input: None,
            }),
            None,
        )]
        .into_iter()
        .collect(),
        ..Hooks::default()
    });
    let asked = Arc::new(ScriptedInteractions::always(answer));
    let mut ctx = context(asked.clone());
    ctx.mode = PermissionMode::BypassPermissions;
    ctx.base_mode = PermissionMode::BypassPermissions;
    let pipeline = Pipeline::new(Arc::new(rust_cli_policy::PolicyGate::default()), hooks);
    let (progress, _updates) = mpsc::channel(4);
    let execution = pipeline
        .execute(
            Arc::new(AlwaysAskTool { ran: ran.clone() }),
            json!({}),
            ctx,
            progress,
            no_tool_start(),
        )
        .await;
    let prompts = asked
        .asked()
        .into_iter()
        .filter_map(|request| match request {
            InteractionRequest::Permission { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    let ran = *ran.lock().unwrap();
    (execution, prompts, ran)
}

#[tokio::test]
async fn a_hook_allow_does_not_skip_an_always_ask_in_the_pipeline() {
    let (execution, prompts, ran) = run_always_ask(PermissionAnswer::Allow {
        remember: Vec::new(),
    })
    .await;
    assert_eq!(prompts, ["Confirm the always-ask tool"]);
    assert_eq!((ran, text(&execution.output)), (1, "ran".to_owned()));
    // Refused at the prompt: the tool does not run at all.
    let (execution, prompts, ran) = run_always_ask(PermissionAnswer::Deny { feedback: None }).await;
    assert_eq!(prompts, ["Confirm the always-ask tool"]);
    assert_eq!(ran, 0);
    assert!(execution.output.is_error);
}

/// Fork: the Host's automation create limit reaches the failure hooks raw, the model as Node's fixed text (no
/// `<tool_use_error>` wrapper), and the loop as a flag (Node `withAutomationCreateLimitTurnStop`).
#[tokio::test]
async fn an_automation_create_limit_gives_the_model_the_fixed_text_and_sets_the_flag() {
    let raw = "[AUTOMATION_CREATE_LIMIT_REACHED] At most 20 automations may be retained. Delete an existing automation.";
    let hooks = Arc::new(Hooks::default());
    let pipeline = Pipeline::new(
        Gate::new(
            PermissionDecision::Allow {
                updated_input: None,
            },
            None,
        ),
        hooks.clone(),
    )
    .with_node_hooks(true);
    let (progress, _updates) = mpsc::channel(4);
    let tool = Arc::new(Failing(Mutex::new(Some(
        ToolError::AutomationCreateLimit {
            message: raw.to_owned(),
        },
    ))));
    let executed = pipeline
        .execute(
            tool,
            json!({}),
            context(Arc::new(ScriptedInteractions::allowing())),
            progress,
            no_tool_start(),
        )
        .await;
    assert!(executed.automation_limit);
    assert!(executed.output.is_error);
    assert_eq!(
        serde_json::to_string(&executed.output.content).unwrap(),
        serde_json::to_string(&[rust_cli_kernel_api::message::ToolResultContent::Text {
            text: rust_cli_kernel_api::automation::CREATE_LIMIT_MODEL_MESSAGE.to_owned()
        }])
        .unwrap()
    );
    let events = hooks.seen.lock().unwrap().clone();
    let payload = &events
        .iter()
        .find(|event| event.name == HookEventName::PostToolUseFailure)
        .expect("the failure hook ran")
        .payload;
    assert_eq!(payload["error"], raw);
}

/// Fork: under Node hooks the PreToolUse and PermissionRequest events carry Node's `riskLevel` and
/// `sideEffectScope` of the tool (`tool/executor/hook-flow.ts`); the Claude Code path leaves them off.
#[tokio::test]
async fn under_node_hooks_the_tool_events_name_the_risk_and_scope() {
    for node_hooks in [true, false] {
        let ran = run_ordered(ask_gate(), &[], node_hooks).await;
        for name in [HookEventName::PreToolUse, HookEventName::PermissionRequest] {
            let event = ran
                .events
                .iter()
                .find(|event| event.name == name)
                .unwrap_or_else(|| panic!("{name:?} ran"));
            let node = &event.context.node;
            if node_hooks {
                // The tool is named Bash: Node's handler says high risk, system scope.
                assert_eq!(node.risk_level.as_deref(), Some("high"), "{name:?}");
                assert_eq!(
                    node.side_effect_scope.as_deref(),
                    Some("system"),
                    "{name:?}"
                );
            } else {
                assert_eq!(node.risk_level, None, "{name:?}");
                assert_eq!(node.side_effect_scope, None, "{name:?}");
            }
        }
        // The post events carry no risk fields in Node.
        for event in ran.events.iter().filter(|event| {
            matches!(
                event.name,
                HookEventName::PostToolUse | HookEventName::PostToolUseFailure
            )
        }) {
            assert_eq!(event.context.node.risk_level, None);
        }
    }
}

/// Fork: Node's Bash resolves a read-only command to `low` and `none` for the permission decision
/// (`resolveBashPermissionCapability`, `PermissionService.resolveCapability`), so the PermissionRequest input carries
/// them; the PreToolUse input keeps the entry's static `high` and `system` (`hook-flow.ts` reads `entry.metadata`).
#[tokio::test]
async fn a_read_only_bash_command_is_low_and_none_for_the_permission_request_only() {
    for (command, request, pre) in [
        ("pwd", ("low", "none"), ("high", "system")),
        ("ls", ("high", "system"), ("high", "system")),
    ] {
        let hooks = Arc::new(Hooks::default());
        let pipeline = Pipeline::new(ask_gate(), hooks.clone()).with_node_hooks(true);
        let (progress, _updates) = mpsc::channel(4);
        pipeline
            .execute(
                Arc::new(Echo),
                json!({"command": command}),
                context(Arc::new(ScriptedInteractions::allowing())),
                progress,
                no_tool_start(),
            )
            .await;
        let events = hooks.seen.lock().unwrap().clone();
        let pair = |name: HookEventName| {
            let node = &events
                .iter()
                .find(|event| event.name == name)
                .unwrap_or_else(|| panic!("{name:?} ran"))
                .context
                .node;
            (
                node.risk_level.clone().unwrap_or_default(),
                node.side_effect_scope.clone().unwrap_or_default(),
            )
        };
        let owned = |(risk, scope): (&str, &str)| (risk.to_owned(), scope.to_owned());
        assert_eq!(
            pair(HookEventName::PermissionRequest),
            owned(request),
            "{command}"
        );
        assert_eq!(pair(HookEventName::PreToolUse), owned(pre), "{command}");
    }
}
