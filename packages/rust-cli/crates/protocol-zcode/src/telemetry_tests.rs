use rust_cli_kernel_api::ids::{CommandId, MessageId, ToolUseId, TurnId};
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, Message, Usage, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::model::BlockDelta;
use rust_cli_kernel_api::session_api::{KernelEvent, TurnOutcome};
use rust_cli_kernel_api::tool::ToolOutput;
use serde_json::{Value, json};

use super::{
    Observed, Provider, Role, SubagentLink, Telemetry, background_source, notification_metas,
    subagent_result_consumed, uuid_v7,
};

/// The fields `conversationTelemetryFactSchema` allows per kind (packages/shared/src/zcode-protocol-v4/telemetry.ts);
/// the schema is strict, so any other field drops the fact on the Host.
fn allowed(kind: &str) -> Vec<&'static str> {
    let mut fields = vec![
        "memoryEnabled",
        "version",
        "eventId",
        "eventSeq",
        "occurredAt",
        "sessionId",
        "sourceCommandId",
        "turnId",
        "kind",
    ];
    fields.extend(match kind {
        "turn.started" => &[
            "inputOrigin",
            "modelName",
            "modelProvider",
            "executionKind",
            "inputSource",
            "backgroundSource",
            "automationId",
            "taskTrigger",
            "scheduledAt",
        ][..],
        "model.request.status" => &[
            "requestId",
            "status",
            "providerId",
            "modelId",
            "providerKind",
            "providerHostname",
            "transport",
            "querySource",
            "queryId",
            "attempt",
            "maxAttempts",
            "durationMs",
        ],
        "stream.chunk" => &[
            "channel",
            "chunkLength",
            "firstChunk",
            "assistantMessageId",
            "partId",
            "parentToolCallId",
        ],
        "tool.lifecycle" => &[
            "phase",
            "toolCallId",
            "toolName",
            "automationId",
            "durationMs",
            "errorCode",
            "errorMessage",
        ],
        "usage.delta" => &[
            "requestId",
            "providerId",
            "modelId",
            "providerKind",
            "providerHostname",
            "inputTokens",
            "outputTokens",
            "totalTokens",
            "reasoningTokens",
            "cacheReadTokens",
            "cacheWriteTokens",
        ],
        "subagent.lifecycle" => &[
            "phase",
            "agentId",
            "agentType",
            "childSessionId",
            "parentToolCallId",
            "background",
            "status",
            "errorMessage",
        ],
        "turn.terminal" => &[
            "status",
            "resultType",
            "durationMs",
            "tokenCount",
            "toolCallCount",
            "errorCode",
            "errorMessage",
            "backgroundSubagentResultConsumed",
        ],
        other => panic!("unexpected kind {other}"),
    });
    fields
}

/// Every fact has only the schema's fields, no empty string field (`min(1)`), and a unique event ID.
pub(crate) fn assert_schema(facts: &[Value]) {
    let mut ids = std::collections::HashSet::new();
    for fact in facts {
        let kind = fact["kind"].as_str().expect("kind");
        let allowed = allowed(kind);
        for (key, value) in fact.as_object().expect("object") {
            assert!(allowed.contains(&key.as_str()), "{kind} has {key}: {fact}");
            assert!(
                value.as_str() != Some(""),
                "{kind} has an empty {key}: {fact}"
            );
        }
        assert!(
            ids.insert(fact["eventId"].as_str().expect("eventId").to_owned()),
            "duplicate event id: {fact}"
        );
    }
}

fn provider() -> Provider {
    Provider {
        provider: "e2e-upstream".into(),
        model: "deepseek-v4-flash".into(),
        kind: Some("anthropic".into()),
        host: Some("127.0.0.1".into()),
    }
}

struct Run {
    telemetry: Telemetry,
    provider: Provider,
    /// The `automationId` the Host sent with the next `TurnStarted`'s input.
    automation: Option<String>,
    seq: u64,
    facts: Vec<Value>,
}

impl Run {
    fn new(session: &str, role: Role) -> Self {
        Self {
            telemetry: Telemetry::new(session, role),
            provider: provider(),
            automation: None,
            seq: 0,
            facts: Vec::new(),
        }
    }

    fn event(&mut self, event: KernelEvent) {
        self.seq += 1;
        let at = Observed {
            scope: "",
            seq: self.seq,
            now: 1_000 + self.seq,
            provider: &self.provider,
            automation: self.automation.as_deref(),
        };
        let facts = self.telemetry.observe(&event, &at);
        self.facts.extend(facts);
    }

    fn admission(&mut self, admitted: Option<&str>) -> Option<Value> {
        let at = Observed {
            scope: "",
            seq: self.seq,
            now: 1_000 + self.seq,
            provider: &self.provider,
            automation: None,
        };
        self.telemetry.turn_admission(&at, admitted)
    }

    fn links(&mut self, links: &[SubagentLink]) -> Vec<String> {
        let mut out = Vec::new();
        self.seq += 1;
        let at = Observed {
            scope: "table-",
            seq: self.seq,
            now: 1_000 + self.seq,
            provider: &self.provider,
            automation: None,
        };
        let spawned = self.telemetry.subagents(links, &at, &mut out);
        self.facts.extend(out);
        spawned
    }

    fn kinds(&self) -> Vec<String> {
        self.facts
            .iter()
            .map(|fact| {
                let kind = fact["kind"].as_str().unwrap_or_default();
                let detail = fact
                    .get("status")
                    .or_else(|| fact.get("phase"))
                    .and_then(Value::as_str);
                detail.map_or_else(|| kind.to_owned(), |detail| format!("{kind}:{detail}"))
            })
            .collect()
    }

    fn assert_schema(&self) {
        assert_schema(&self.facts);
    }
}

fn turn_started(turn: &str, command: Option<&str>) -> KernelEvent {
    KernelEvent::TurnStarted {
        turn: TurnId::new(turn),
        command: command.map(CommandId::new),
    }
}

fn text_delta(turn: &str, response: u32, text: &str) -> KernelEvent {
    KernelEvent::StreamDelta {
        turn: TurnId::new(turn),
        response,
        index: 0,
        delta: BlockDelta::Text(text.into()),
    }
}

fn assistant(id: &str, input: u64, output: u64) -> KernelEvent {
    KernelEvent::MessageDone {
        message: Message::Assistant(AssistantMessage {
            id: MessageId::new(id),
            content: vec![],
            model: "deepseek-v4-flash".into(),
            stop_reason: None,
            usage: Some(Usage {
                input_tokens: input,
                output_tokens: output,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
            }),
        }),
    }
}

fn finished(turn: &str) -> KernelEvent {
    KernelEvent::TurnFinished {
        turn: TurnId::new(turn),
        outcome: TurnOutcome::Success,
        usage: None,
    }
}

#[test]
fn a_plain_turn_reports_its_request_usage_and_terminal() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    run.event(text_delta("turn_1", 0, "hello"));
    run.event(text_delta("turn_1", 0, " there"));
    run.event(assistant("msg_1", 128, 12));
    run.event(finished("turn_1"));

    assert_eq!(
        run.kinds(),
        [
            "turn.started",
            "model.request.status:model_request_started",
            "stream.chunk",
            "stream.chunk",
            "model.request.status:model_request_completed",
            "usage.delta",
            "turn.terminal:success",
        ]
    );
    run.assert_schema();
    let facts = &run.facts;
    assert!(facts.iter().all(|fact| fact["sourceCommandId"] == "cmd-1"));
    assert_eq!(facts[0]["modelName"], "deepseek-v4-flash");
    assert_eq!(facts[2]["firstChunk"], true);
    assert_eq!(facts[3]["firstChunk"], false);
    assert_eq!(facts[1]["requestId"], facts[5]["requestId"]);
    assert_eq!(facts[1]["providerHostname"], "127.0.0.1");
    assert_eq!(facts[1]["querySource"], "main_turn");
    assert_eq!(facts[5]["totalTokens"], 140);
    assert_eq!(facts[6]["tokenCount"], 140);
    assert_eq!(facts[6]["toolCallCount"], 0);
    assert_eq!(facts[6]["resultType"], "success");
}

/// A queued item promoted by `sendQueuedNow` restarts under a fresh kernel command id, but the Host's prompt seed
/// (and so its lifecycle) is keyed by the queued item's own command id: Node starts the promoted turn with
/// `inputId: queueItem.sourceCommandId` (`zcode-protocol-v4/commands/handlers/queue.ts`). Every fact of the turn
/// must carry that source id, or the Host's telemetry never finds the lifecycle and reports no `message_completion`.
#[test]
fn a_promoted_turn_reports_the_queued_items_source_command() {
    let mut run = Run::new("sess_main", Role::Main);
    run.telemetry.alias_command("promote:send", "queued-1");
    run.event(turn_started("turn_2", Some("promote:send")));
    run.event(text_delta("turn_2", 0, "hello"));
    run.event(assistant("msg_2", 128, 12));
    run.event(finished("turn_2"));

    let commands: Vec<&str> = run
        .facts
        .iter()
        .filter_map(|fact| fact["sourceCommandId"].as_str())
        .collect();
    assert!(!commands.is_empty());
    assert!(commands.iter().all(|command| *command == "queued-1"));
    assert!(run.facts.iter().any(|fact| fact["kind"] == "turn.terminal"));
}

/// Node `normalizeTurnAdmission`: the first input of a session reads `isFirstMessage: true`, a later one `false`, and the
/// admitted delivery gives the send mode (`startNow` is `direct`, `queue` is `queued`). The Host reports both on the
/// turn's `message_completion`, so the notification must name the same command as the turn's facts.
#[test]
fn a_turn_admission_names_first_message_and_send_mode() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    let first = run.admission(Some("startNow")).expect("an admission");
    assert_eq!(first["kind"], "turn.admission");
    assert_eq!(first["sourceCommandId"], "cmd-1");
    assert_eq!(first["turnId"], "turn_1");
    assert_eq!(first["isFirstMessage"], true);
    assert_eq!(first["sendMode"], "direct");
    run.event(finished("turn_1"));

    run.event(turn_started("turn_2", Some("cmd-2")));
    let second = run.admission(Some("queue")).expect("an admission");
    assert_eq!(second["isFirstMessage"], false);
    assert_eq!(second["sendMode"], "queued");
    assert_eq!(second["sourceCommandId"], "cmd-2");
    run.event(finished("turn_2"));

    // A wake turn has no input command, so it has no admission; a history seeds the count.
    run.event(turn_started("turn_3", None));
    assert!(run.admission(Some("queue")).is_none());
    let mut reopened = Run::new("sess_old", Role::Main);
    reopened.telemetry.seed_inputs(3);
    reopened.event(turn_started("turn_9", Some("cmd-9")));
    assert_eq!(reopened.admission(None).unwrap()["isFirstMessage"], false);
    assert!(reopened.admission(None).unwrap().get("sendMode").is_none());
}

/// The Host reports `message_completion` on `turn.terminal`, so the admission of a turn that starts and ends in one write
/// must come before its terminal: it is sent in the facts channel, ahead of the turn's later facts.
#[test]
fn an_admission_keeps_its_place_before_the_turn_terminal() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    let admission = run.admission(Some("startNow")).unwrap();
    run.facts.push(admission);
    run.event(finished("turn_1"));
    let kinds: Vec<&str> = run
        .facts
        .iter()
        .filter_map(|f| f["kind"].as_str())
        .collect();
    assert_eq!(kinds, ["turn.started", "turn.admission", "turn.terminal"]);
    assert_eq!(super::fact_method(&run.facts[1]), super::ADMISSION);
    assert_eq!(super::fact_method(&run.facts[0]), super::FACT);
}

#[test]
fn a_tool_turn_reports_the_tool_lifecycle() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    run.event(KernelEvent::ToolInputStarted {
        turn: TurnId::new("turn_1"),
        response: 0,
        index: 0,
        tool_use: ToolUseId::new("toolu_1"),
        name: "Bash".into(),
    });
    run.event(assistant("msg_1", 128, 16));
    run.event(KernelEvent::ToolStarted {
        tool_use: ToolUseId::new("toolu_1"),
        name: "Bash".into(),
        input: json!({"command": "true"}),
    });
    run.event(KernelEvent::ToolDone {
        tool_use: ToolUseId::new("toolu_1"),
        output: ToolOutput {
            content: vec![],
            is_error: false,
            display: Value::Null,
        },
    });
    run.event(text_delta("turn_1", 1, "done"));
    run.event(assistant("msg_2", 128, 12));
    run.event(finished("turn_1"));

    assert_eq!(
        run.kinds(),
        [
            "turn.started",
            "model.request.status:model_request_started",
            "tool.lifecycle:scheduled",
            "model.request.status:model_request_completed",
            "usage.delta",
            "tool.lifecycle:started",
            "tool.lifecycle:completed",
            "model.request.status:model_request_started",
            "stream.chunk",
            "model.request.status:model_request_completed",
            "usage.delta",
            "turn.terminal:success",
        ]
    );
    run.assert_schema();
    let tool = &run.facts[6];
    assert_eq!(tool["toolName"], "Bash");
    assert_eq!(tool["toolCallId"], "toolu_1");
    assert_eq!(tool["durationMs"], 1);
    let terminal = run.facts.last().expect("terminal");
    assert_eq!(terminal["toolCallCount"], 1);
    assert_eq!(terminal["tokenCount"], 284);
    assert_ne!(run.facts[1]["requestId"], run.facts[7]["requestId"]);
}

/// A call refused at its permission check is scheduled and ends as a failed tool, but it never starts: no started
/// fact, no duration, and the turn counts no tool call.
#[test]
fn a_refused_tool_reports_scheduled_and_failed_but_never_started() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    run.event(assistant("msg_1", 128, 16));
    run.event(KernelEvent::ToolScheduled {
        tool_use: ToolUseId::new("toolu_1"),
        name: "Bash".into(),
        input: json!({"command": "rm x"}),
    });
    run.event(KernelEvent::ToolDone {
        tool_use: ToolUseId::new("toolu_1"),
        output: ToolOutput {
            content: vec![rust_cli_kernel_api::message::ToolResultContent::Text {
                text: "Permission to use Bash has been denied.".into(),
            }],
            is_error: true,
            display: Value::Null,
        },
    });
    run.event(finished("turn_1"));

    let kinds = run.kinds();
    assert!(
        kinds.contains(&"tool.lifecycle:scheduled".to_owned()),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&"tool.lifecycle:failed".to_owned()),
        "{kinds:?}"
    );
    assert!(
        !kinds.contains(&"tool.lifecycle:started".to_owned()),
        "{kinds:?}"
    );
    run.assert_schema();
    let failed = run
        .facts
        .iter()
        .find(|fact| fact["phase"] == "failed")
        .expect("the failed fact");
    assert_eq!(failed["toolName"], "Bash");
    assert!(failed["durationMs"].is_null(), "{failed}");
    let terminal = run.facts.last().expect("terminal");
    assert_eq!(terminal["toolCallCount"], 0);
}

#[test]
fn a_wake_turn_gets_a_fresh_command_and_its_background_source() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_2", None));
    assert!(run.facts.is_empty(), "the start waits for the notification");
    run.event(KernelEvent::MessageDone {
        message: Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: MessageId::new("msg_n"),
            content: vec![ContentBlock::Text {
                text:
                    "<task-notification>\n<task-id>agent_1</task-id>\n<status>completed</status>\n\
                       <summary>Agent \"Check history\" completed</summary>\n</task-notification>"
                        .into(),
            }],
            origin: UserOrigin::Meta {
                source: "task_notification".into(),
            },
        }),
    });
    run.event(text_delta("turn_2", 0, "ok"));
    run.event(assistant("msg_3", 128, 12));
    run.event(finished("turn_2"));

    run.assert_schema();
    let started = &run.facts[0];
    assert_eq!(started["kind"], "turn.started");
    assert_eq!(started["inputSource"], "background_task");
    assert_eq!(started["backgroundSource"], "subagent");
    // The held start keeps the seq of its TurnStarted.
    assert_eq!(started["eventSeq"], 1);
    let command = started["sourceCommandId"].as_str().expect("command");
    assert_eq!(&command[14..15], "7", "a UUID v7: {command}");
    assert!(
        run.facts
            .iter()
            .all(|fact| fact["sourceCommandId"] == command)
    );
    let terminal = run.facts.last().expect("terminal");
    assert_eq!(terminal["backgroundSubagentResultConsumed"], true);
}

#[test]
fn subagent_rows_report_spawn_and_stop_once() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    let link = |status: &str| SubagentLink {
        agent: "agent_1".into(),
        agent_type: Some("general-purpose".into()),
        child: "sess_subagent_agent_1".into(),
        parent_tool: "toolu_agent".into(),
        background: true,
        status: status.into(),
        turn: Some("turn_1".into()),
    };
    assert_eq!(run.links(&[link("running")]), ["sess_subagent_agent_1"]);
    assert!(run.links(&[link("running")]).is_empty());
    run.event(finished("turn_1"));
    run.links(&[link("success")]);
    run.links(&[link("success")]);

    assert_eq!(
        run.kinds(),
        [
            "turn.started",
            "subagent.lifecycle:running",
            "turn.terminal:success",
            "subagent.lifecycle:completed",
        ]
    );
    run.assert_schema();
    let spawned = &run.facts[1];
    assert_eq!(spawned["phase"], "spawned");
    assert_eq!(spawned["sourceCommandId"], "cmd-1");
    assert_eq!(spawned["background"], true);
    assert_eq!(spawned["childSessionId"], "sess_subagent_agent_1");
    let stopped = &run.facts[3];
    assert_eq!(stopped["phase"], "stopped");
    assert!(stopped.get("sourceCommandId").is_none());
    assert_eq!(stopped["turnId"], "turn_1");
}

#[test]
fn a_child_run_reports_under_the_child_session_without_a_command() {
    let mut run = Run::new("sess_subagent_agent_1", Role::Child);
    run.event(turn_started("turn_c", None));
    run.event(text_delta("turn_c", 0, "child"));
    run.event(assistant("msg_c", 128, 12));
    run.event(finished("turn_c"));

    assert_eq!(
        run.kinds(),
        [
            "turn.started",
            "model.request.status:model_request_started",
            "stream.chunk",
            "model.request.status:model_request_completed",
            "usage.delta",
            "turn.terminal:success",
        ]
    );
    run.assert_schema();
    assert_eq!(run.facts[0]["inputSource"], "subagent");
    assert_eq!(run.facts[1]["querySource"], "subagent");
    assert!(
        run.facts
            .iter()
            .all(|fact| fact.get("sourceCommandId").is_none())
    );
    assert!(
        run.facts
            .iter()
            .all(|fact| fact["sessionId"] == "sess_subagent_agent_1")
    );
}

#[test]
fn uuid_v7_has_the_version_and_variant_bits() {
    let id = uuid_v7(0x0190_0000_0001);
    assert_eq!(id.len(), 36);
    assert_eq!(&id[..13], "01900000-0001");
    assert_eq!(&id[14..15], "7");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
}

#[test]
fn a_subagent_notification_merged_into_a_user_turn_marks_it_consumed() {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    run.event(KernelEvent::MessageDone {
        message: Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: MessageId::new("msg_n"),
            content: vec![ContentBlock::Text {
                text: "<system-reminder>\n<task-notification>\n<task-id>agent_1</task-id>\n\
                       <summary>Agent \"Check\" completed</summary>\n</task-notification>"
                    .into(),
            }],
            origin: UserOrigin::Meta {
                source: "task_notification".into(),
            },
        }),
    });
    run.event(finished("turn_1"));

    run.assert_schema();
    let started = &run.facts[0];
    assert!(
        started.get("inputSource").is_none(),
        "a user turn keeps its own source"
    );
    let terminal = run.facts.last().expect("terminal");
    assert_eq!(terminal["backgroundSubagentResultConsumed"], true);
}

#[test]
fn a_subagent_notification_merged_at_a_tool_boundary_marks_the_turn_consumed() {
    use rust_cli_kernel_api::hooks::queued_command;
    use rust_cli_kernel_api::message::AttachmentMessage;

    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    run.event(KernelEvent::MessageDone {
        message: Message::Attachment(AttachmentMessage {
            id: MessageId::new("msg_a"),
            source: queued_command::SOURCE.into(),
            text: "<system-reminder>\n<task-notification>\n<task-id>agent_1</task-id>\n\
                   <summary>Agent \"Check\" completed</summary>\n</task-notification>"
                .into(),
            data: json!({ queued_command::MODE_KEY: queued_command::TASK_NOTIFICATION }),
        }),
    });
    run.event(finished("turn_1"));

    run.assert_schema();
    let terminal = run.facts.last().expect("terminal");
    assert_eq!(terminal["backgroundSubagentResultConsumed"], true);
}

#[test]
fn a_resumed_subagent_reports_a_second_lifecycle_pair() {
    let mut run = Run::new("sess_main", Role::Main);
    let link = |status: &str| SubagentLink {
        agent: "agent_1".into(),
        agent_type: Some("general-purpose".into()),
        child: "sess_subagent_agent_1".into(),
        parent_tool: "toolu_agent".into(),
        background: true,
        status: status.into(),
        turn: Some("turn_1".into()),
    };
    run.event(turn_started("turn_1", Some("cmd-1")));
    assert_eq!(run.links(&[link("running")]), ["sess_subagent_agent_1"]);
    run.event(finished("turn_1"));
    run.links(&[link("success")]);
    // `SendMessage` in a later turn resumes the settled agent: its row runs again and the run is read again.
    run.event(turn_started("turn_2", Some("cmd-2")));
    assert_eq!(run.links(&[link("running")]), ["sess_subagent_agent_1"]);
    run.event(finished("turn_2"));
    run.links(&[link("success")]);

    assert_eq!(
        run.kinds(),
        [
            "turn.started",
            "subagent.lifecycle:running",
            "turn.terminal:success",
            "subagent.lifecycle:completed",
            "turn.started",
            "subagent.lifecycle:running",
            "turn.terminal:success",
            "subagent.lifecycle:completed",
        ]
    );
    run.assert_schema();
    let respawned = &run.facts[5];
    assert_eq!(respawned["phase"], "spawned");
    assert_eq!(respawned["turnId"], "turn_2");
    assert_eq!(respawned["sourceCommandId"], "cmd-2");
    // Node reports the stop under the turn of its spawn (the resuming turn), not the row's launch turn.
    assert_eq!(run.facts[7]["turnId"], "turn_2");
}

#[test]
fn a_subagent_without_its_call_id_omits_the_parent_tool_call() {
    let mut run = Run::new("sess_main", Role::Main);
    run.links(&[SubagentLink {
        agent: "agent_1".into(),
        agent_type: None,
        child: "sess_subagent_agent_1".into(),
        parent_tool: String::new(),
        background: false,
        status: "running".into(),
        turn: None,
    }]);
    run.assert_schema();
    assert!(run.facts[0].get("parentToolCallId").is_none());
}

/// One task-notification block of a batch, for a finished subagent or background command.
fn finished_notice(summary: &str) -> String {
    format!(
        "<task-notification>\n<task-id>agent_1</task-id>\n<status>completed</status>\n\
         <summary>{summary}</summary>\n</task-notification>"
    )
}

/// The real stall reminder text: Node's golden output of `formatBackgroundSubagentStallNotification` (the agents
/// crate's fixture). The reminder is not wrapped in `<task-notification>`, so it has no notification meta at all
/// (review of #420, finding D).
fn stall_notice() -> String {
    let golden: Value = serde_json::from_str(include_str!("../../agents/src/stall_golden.json"))
        .expect("golden fixture is JSON");
    golden["basic"]
        .as_str()
        .expect("basic golden text")
        .to_owned()
}

fn source_of(texts: &[String]) -> Option<String> {
    background_source(&notification_metas(texts.iter().map(String::as_str)))
}

#[test]
fn a_batch_of_only_stall_reminders_has_no_background_source() {
    assert_eq!(source_of(&[stall_notice()]), None);
}

#[test]
fn a_stall_reminder_does_not_hide_the_result_it_is_batched_with() {
    let agent = finished_notice("Agent \"Check history\" completed");
    let bash = finished_notice("Background command \"Build\" completed");
    assert_eq!(
        source_of(&[stall_notice(), bash.clone()]).as_deref(),
        Some("bash")
    );
    assert_eq!(
        source_of(&[bash, stall_notice()]).as_deref(),
        Some("bash"),
        "batch order does not change the source"
    );
    assert_eq!(
        source_of(&[agent, stall_notice()]).as_deref(),
        Some("subagent")
    );
}

#[test]
fn a_single_background_command_result_names_bash() {
    let bash = finished_notice("Background command \"Build\" completed");
    assert_eq!(source_of(&[bash]).as_deref(), Some("bash"));
}

#[test]
fn results_from_different_sources_have_no_background_source() {
    let agent = finished_notice("Agent \"Check history\" completed");
    let bash = finished_notice("Background command \"Build\" completed");
    assert_eq!(source_of(&[agent.clone(), bash.clone()]), None);
    assert_eq!(source_of(&[bash, agent]), None);
}

#[test]
fn a_stall_reminder_is_not_a_consumed_subagent_result() {
    assert!(notification_metas([stall_notice().as_str()]).is_empty());
    assert!(!subagent_result_consumed(&notification_metas([
        stall_notice().as_str()
    ])));
    let agent = finished_notice("Agent \"Check history\" completed");
    assert!(subagent_result_consumed(&notification_metas([
        agent.as_str()
    ])));
    let bash = finished_notice("Background command \"Build\" completed");
    assert!(!subagent_result_consumed(&notification_metas([
        bash.as_str()
    ])));
}

/// The `turn.started` fact of a main turn whose input came with `automation` (Node `automationAdmission`).
fn automation_turn(command: &str, automation: Option<&str>) -> Value {
    let mut run = Run::new("sess_main", Role::Main);
    run.automation = automation.map(str::to_owned);
    run.event(turn_started("turn_1", Some(command)));
    run.assert_schema();
    run.facts[0].clone()
}

#[test]
fn an_automation_turn_carries_its_automation_and_trigger() {
    // "Run now": `automationId:manual:<uuid>`.
    let manual = automation_turn("auto_1:manual:7f1c", Some("auto_1"));
    assert_eq!(manual["sourceCommandId"], "auto_1:manual:7f1c");
    assert_eq!(manual["automationId"], "auto_1");
    assert_eq!(manual["taskTrigger"], "manual");
    assert!(manual.get("scheduledAt").is_none());
    // A scheduled run: `automationId:<scheduledAt>`.
    let scheduled = automation_turn("auto_1:1800000000000", Some("auto_1"));
    assert_eq!(scheduled["automationId"], "auto_1");
    assert_eq!(scheduled["taskTrigger"], "schedule");
    assert_eq!(scheduled["scheduledAt"], 1_800_000_000_000_u64);
    // A command that is not this automation's run id keeps only the automation (Node does not guess the trigger).
    for command in [
        "cmd-1",
        "auto_2:manual:7f1c",
        "auto_1:manual:",
        "auto_1:0",
        "auto_1:soon",
    ] {
        let fact = automation_turn(command, Some("auto_1"));
        assert_eq!(fact["automationId"], "auto_1", "{command}");
        assert!(fact.get("taskTrigger").is_none(), "{command}");
        assert!(fact.get("scheduledAt").is_none(), "{command}");
    }
    // An ordinary input: no automation fields, even when the command looks like a run id.
    let plain = automation_turn("auto_1:manual:7f1c", None);
    for key in ["automationId", "taskTrigger", "scheduledAt"] {
        assert!(plain.get(key).is_none(), "{key}");
    }
}

#[test]
fn a_child_turn_carries_no_automation() {
    let mut run = Run::new("sess_child", Role::Child);
    run.automation = Some("auto_1".to_owned());
    run.event(turn_started("turn_1", Some("auto_1:manual:7f1c")));
    assert!(run.facts[0].get("automationId").is_none());
}

/// The `tool.lifecycle:completed` fact of one `name` call whose output text is `text`.
fn tool_completed(name: &str, text: &str, is_error: bool) -> Value {
    let mut run = Run::new("sess_main", Role::Main);
    run.event(turn_started("turn_1", Some("cmd-1")));
    run.event(KernelEvent::ToolStarted {
        tool_use: ToolUseId::new("toolu_1"),
        name: name.into(),
        input: json!({}),
    });
    run.event(KernelEvent::ToolDone {
        tool_use: ToolUseId::new("toolu_1"),
        output: ToolOutput {
            content: vec![rust_cli_kernel_api::message::ToolResultContent::Text {
                text: text.to_owned(),
            }],
            is_error,
            display: Value::Null,
        },
    });
    run.assert_schema();
    run.facts.last().expect("tool fact").clone()
}

#[test]
fn a_completed_cron_create_names_the_created_automation() {
    let created = r#"{"automation":{"automationId":"auto_9","title":"Build"},"message":"Created"}"#;
    assert_eq!(
        tool_completed("CronCreate", created, false)["automationId"],
        "auto_9"
    );
    // Node reads it only from a completed CronCreate whose output is the created automation.
    assert!(
        tool_completed("CronCreate", created, true)
            .get("automationId")
            .is_none()
    );
    assert!(
        tool_completed("CronUpdate", created, false)
            .get("automationId")
            .is_none()
    );
    assert!(
        tool_completed("CronCreate", "not json", false)
            .get("automationId")
            .is_none()
    );
    assert!(
        tool_completed("CronCreate", r#"{"automation":{"automationId":""}}"#, false)
            .get("automationId")
            .is_none()
    );
}
