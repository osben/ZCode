//! 输入 JSON 的字段与键序（spec §3.1）。

use rust_cli_kernel_api::hooks::{HookContext, HookEventName};
use rust_cli_kernel_api::ids::{AgentId, SessionId};
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::PermissionMode;
use serde_json::json;

use super::*;
use crate::test_support::workspace;

#[test]
fn base_fields_come_first_in_order() {
    let event = HookEvent {
        context: HookContext {
            mode: Some(PermissionMode::AcceptEdits),
            agent: Some(AgentId::new("agent_1")),
            agent_type: Some("Explore".to_owned()),
            ..HookContext::default()
        },
        ..HookEvent::new(
            HookEventName::PreToolUse,
            SessionId::new("sess_1"),
            workspace(),
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "toolu_1"}),
        )
    };
    assert_eq!(
        build(&event, "/Users/dev/project/sub").to_string(),
        r#"{"session_id":"sess_1","transcript_path":"","cwd":"/Users/dev/project/sub","permission_mode":"acceptEdits","agent_id":"agent_1","agent_type":"Explore","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"},"tool_use_id":"toolu_1"}"#
    );
}

#[test]
fn absent_context_fields_are_omitted() {
    let event = HookEvent::new(
        HookEventName::Notification,
        SessionId::new("sess_1"),
        workspace(),
        json!({"message": "m", "notification_type": "idle_prompt"}),
    );
    assert_eq!(
        build(&event, "/w").to_string(),
        r#"{"session_id":"sess_1","transcript_path":"","cwd":"/w","hook_event_name":"Notification","message":"m","notification_type":"idle_prompt"}"#
    );
    assert_eq!(hook_name("PreToolUse", Some("Bash")), "PreToolUse:Bash");
    assert_eq!(hook_name("Stop", None), "Stop");
}

#[test]
fn node_input_adds_camel_case_base_and_tool_fields_equal_to_their_aliases() {
    let event = HookEvent {
        context: HookContext {
            mode: Some(PermissionMode::AcceptEdits),
            agent_type: Some("Explore".to_owned()),
            ..HookContext::default()
        },
        ..HookEvent::new(
            HookEventName::PostToolUse,
            SessionId::new("sess_1"),
            workspace(),
            json!({"tool_name": "Write", "tool_input": {"file_path": "a"}, "tool_response": [{"type": "text"}], "tool_use_id": "toolu_1"}),
        )
    };
    let input = node_compatible(&event, "/w", 0);
    let text = with_transcript(input, "/tmp/zcode-hook-x/transcript.jsonl");
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["hookEventName"], "PostToolUse");
    assert_eq!(value["hook_event_name"], "PostToolUse");
    assert_eq!(value["sessionId"], "sess_1");
    assert_eq!(value["session_id"], "sess_1");
    assert_eq!(value["cwd"], "/w");
    assert_eq!(value["mode"], "edit");
    assert_eq!(value["permission_mode"], "edit");
    assert_eq!(value["agentName"], "Explore");
    assert_eq!(value["agent_type"], "Explore");
    assert_eq!(
        value["transcriptPath"],
        "/tmp/zcode-hook-x/transcript.jsonl"
    );
    assert_eq!(
        value["transcript_path"],
        "/tmp/zcode-hook-x/transcript.jsonl"
    );
    assert_eq!(value["toolName"], "Write");
    assert_eq!(value["toolInput"], json!({"file_path": "a"}));
    assert_eq!(value["toolCallId"], "toolu_1");
    assert_eq!(value["toolResponse"], json!([{"type": "text"}]));
}

#[test]
fn node_input_takes_the_session_mode_where_the_event_has_no_permission_mode() {
    let event = HookEvent {
        context: HookContext {
            session_mode: Some(PermissionMode::Default),
            ..HookContext::default()
        },
        ..HookEvent::new(
            HookEventName::SessionStart,
            SessionId::new("sess_1"),
            workspace(),
            json!({"source": "startup", "model": "m"}),
        )
    };
    let value: serde_json::Value =
        serde_json::from_str(&with_transcript(node_compatible(&event, "/w", 0), "/t")).unwrap();
    assert_eq!(value["mode"], "build");
    assert_eq!(value["permission_mode"], "build");
    assert!(value.get("toolName").is_none());
    // The Claude Code stdin keeps SessionStart without `permission_mode`.
    assert!(build(&event, "/w").get("permission_mode").is_none());
}

#[test]
fn transcript_text_is_the_stop_reply_or_the_prompt() {
    let stop = HookEvent::new(
        HookEventName::Stop,
        SessionId::new("sess_1"),
        workspace(),
        json!({"stop_hook_active": false, "last_assistant_message": "done"}),
    );
    assert_eq!(
        transcript_text(&stop),
        "{\"message\":{\"content\":[{\"text\":\"done\",\"type\":\"text\"}],\"role\":\"assistant\"}}\n"
    );
    let prompt = HookEvent::new(
        HookEventName::UserPromptSubmit,
        SessionId::new("sess_1"),
        workspace(),
        json!({"prompt": "hi"}),
    );
    assert_eq!(
        transcript_text(&prompt),
        "{\"message\":{\"content\":[{\"text\":\"hi\",\"type\":\"text\"}],\"role\":\"user\"}}\n"
    );
    let tool = HookEvent::new(
        HookEventName::PreToolUse,
        SessionId::new("sess_1"),
        workspace(),
        json!({"tool_name": "Bash"}),
    );
    assert_eq!(transcript_text(&tool), "");
}

fn node(
    name: HookEventName,
    context: HookContext,
    payload: serde_json::Value,
) -> serde_json::Value {
    let event = HookEvent {
        context,
        ..HookEvent::new(name, SessionId::new("sess_1"), workspace(), payload)
    };
    // 2025-11-13T00:00:00.000Z
    serde_json::from_str(&with_transcript(
        node_compatible(&event, "/w", 1_762_992_000_000),
        "/t",
    ))
    .unwrap()
}

/// Fork: Node's `HookInput` fields that Rust has the data for (`contracts/src/hooks/index.ts`; the Node hook callers
/// `runtime/methods/hooks.ts`, `tool/executor/hook-flow.ts`).
#[test]
fn node_input_carries_the_node_event_fields() {
    let stop = node(
        HookEventName::Stop,
        HookContext::default(),
        json!({"stop_hook_active": true, "last_assistant_message": "done"}),
    );
    assert_eq!(stop["timestamp"], "2025-11-13T00:00:00.000Z");
    assert_eq!(stop["responseText"], "done");
    assert_eq!(stop["responsePreview"], "done");
    assert_eq!(stop["stopHookActive"], true);

    let failure = node(
        HookEventName::PostToolUseFailure,
        HookContext::default(),
        json!({"tool_name": "Bash", "error": "boom", "is_interrupt": false,
               "error_details": {"message": "boom", "type": "tool_execution_failed"}}),
    );
    assert_eq!(failure["isInterrupt"], false);
    assert_eq!(failure["error"], "boom");
    assert_eq!(failure["error_details"]["type"], "tool_execution_failed");

    let suggestions = json!([{"type": "addRules"}]);
    let request = node(
        HookEventName::PermissionRequest,
        HookContext::default(),
        json!({"tool_name": "Bash", "permission_suggestions": suggestions}),
    );
    assert_eq!(request["permissionSuggestions"], suggestions);

    let compact = node(
        HookEventName::PreCompact,
        HookContext::default(),
        json!({"trigger": "manual", "custom_instructions": "keep it"}),
    );
    assert_eq!(compact["customInstructions"], "keep it");
    assert_eq!(compact["trigger"], "manual");

    let start = node(
        HookEventName::SessionStart,
        HookContext {
            selection: Some(ModelSelection::new("zhipu", "glm-5")),
            ..HookContext::default()
        },
        json!({"source": "startup", "model": "glm-5"}),
    );
    assert_eq!(start["model"], "zhipu/glm-5");
    assert_eq!(start["source"], "startup");
    // Without the selection the model id stays as the Claude Code input has it.
    let compacted = node(
        HookEventName::SessionStart,
        HookContext::default(),
        json!({"source": "compact", "model": "glm-5"}),
    );
    assert_eq!(compacted["model"], "glm-5");
}

/// Node `truncateForHook` (Stop, 4000 characters and `...`) and `previewHookValue` (PostToolUse, the JSON text cut at
/// 4000 characters and `...[truncated]`), counted in UTF-16 units as JS strings are.
#[test]
fn node_previews_cut_at_four_thousand_characters() {
    let long = "é".repeat(4001);
    let stop = node(
        HookEventName::Stop,
        HookContext::default(),
        json!({"stop_hook_active": false, "last_assistant_message": long}),
    );
    assert_eq!(stop["responseText"], long.as_str());
    assert_eq!(
        stop["responsePreview"],
        format!("{}...", "é".repeat(4000)).as_str()
    );

    let content = json!([{"type": "text", "text": "ran ls"}]);
    let short = node(
        HookEventName::PostToolUse,
        HookContext::default(),
        json!({"tool_name": "Bash", "tool_response": content}),
    );
    assert_eq!(short["toolResultPreview"], content.to_string().as_str());
    let text = json!("x".repeat(4001));
    let long = node(
        HookEventName::PostToolUse,
        HookContext::default(),
        json!({"tool_name": "Bash", "tool_response": text}),
    );
    // A string response is previewed as is, not as JSON.
    assert_eq!(
        long["toolResultPreview"],
        format!("{}...[truncated]", "x".repeat(4000)).as_str()
    );
}

/// Node always sends `mode` (`HookInput.mode` is required); an event without one takes the default mode's name.
#[test]
fn node_input_always_has_a_mode() {
    let notification = node(
        HookEventName::Notification,
        HookContext::default(),
        json!({"message": "m", "notification_type": "permission_prompt"}),
    );
    assert_eq!(notification["mode"], "build");
    assert_eq!(notification["permission_mode"], "build");
}

/// Node always sends the Stop reply (`responseText: ""` for a reply without text); the Claude Code input omits
/// `last_assistant_message` then.
#[test]
fn node_stop_input_without_reply_text_sends_empty_strings() {
    let stop = node(
        HookEventName::Stop,
        HookContext::default(),
        json!({"stop_hook_active": false}),
    );
    assert_eq!(stop["last_assistant_message"], "");
    assert_eq!(stop["responseText"], "");
    assert_eq!(stop["responsePreview"], "");
}

/// Fork: `traceId`, `turnId`, the risk fields and the compact token counts of Node's stdin
/// (specs/fork-rust-hook-node-fields.md). The trace is the uuid of the turn (of the session outside a turn).
#[test]
fn node_input_carries_the_turn_trace_risk_and_token_fields() {
    use rust_cli_kernel_api::hooks::NodeHookFields;
    use rust_cli_kernel_api::ids::TurnId;
    let in_turn = node(
        HookEventName::PreToolUse,
        HookContext {
            node: NodeHookFields {
                turn: Some(TurnId::new("turn_8f0c1d2e-0000-4000-8000-000000000001")),
                risk_level: Some("high".to_owned()),
                side_effect_scope: Some("system".to_owned()),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"tool_name": "Bash", "tool_input": {}, "tool_use_id": "t1"}),
    );
    assert_eq!(in_turn["traceId"], "8f0c1d2e-0000-4000-8000-000000000001");
    assert_eq!(
        in_turn["turnId"],
        "turn_8f0c1d2e-0000-4000-8000-000000000001"
    );
    assert_eq!(in_turn["riskLevel"], "high");
    assert_eq!(in_turn["sideEffectScope"], "system");
    assert!(in_turn.get("preCompactTokenCount").is_none());

    // Outside a turn there is no `turnId`; the trace comes from the session id.
    let outside = node(
        HookEventName::SessionEnd,
        HookContext::default(),
        json!({"reason": "other"}),
    );
    assert_eq!(outside["traceId"], "1");
    assert!(outside.get("turnId").is_none());
    assert!(outside.get("riskLevel").is_none());
    assert!(outside.get("sideEffectScope").is_none());

    let post = node(
        HookEventName::PostCompact,
        HookContext {
            node: NodeHookFields {
                pre_compact_tokens: Some(1200),
                post_compact_tokens: Some(345),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"trigger": "auto", "compact_summary": "s"}),
    );
    assert_eq!(post["preCompactTokenCount"], 1200);
    assert_eq!(post["postCompactTokenCount"], 345);
}

/// The Claude Code input never carries the Node-only keys.
#[test]
fn the_claude_code_input_has_none_of_the_node_only_fields() {
    use rust_cli_kernel_api::hooks::NodeHookFields;
    let event = HookEvent {
        context: HookContext {
            node: NodeHookFields {
                risk_level: Some("high".to_owned()),
                pre_compact_tokens: Some(1),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        ..HookEvent::new(
            HookEventName::PreToolUse,
            SessionId::new("sess_1"),
            workspace(),
            json!({"tool_name": "Bash", "tool_input": {}, "tool_use_id": "t1"}),
        )
    };
    let text = build(&event, "/w").to_string();
    for key in [
        "traceId",
        "turnId",
        "riskLevel",
        "sideEffectScope",
        "TokenCount",
    ] {
        assert!(!text.contains(key), "{key}: {text}");
    }
}

/// Fork: the inputs Node's stdin carries for Stop, PermissionRequest, UserPromptSubmit and SessionEnd
/// (`runtime/methods/hooks.ts`, `tool/executor/hook-flow.ts`; specs/fork-rust-hook-blocked-prompt-inputs.md).
#[test]
fn node_input_carries_the_stop_count_the_permission_reason_and_the_attachments() {
    use rust_cli_kernel_api::hooks::NodeHookFields;
    let stop = node(
        HookEventName::Stop,
        HookContext {
            node: NodeHookFields {
                tool_calls: Some(3),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"stop_hook_active": false, "last_assistant_message": "done"}),
    );
    assert_eq!(stop["toolCallCount"], 3);
    // Node's count is a plain number even when no tool ran.
    let none = node(
        HookEventName::Stop,
        HookContext {
            node: NodeHookFields {
                tool_calls: Some(0),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"stop_hook_active": false}),
    );
    assert_eq!(none["toolCallCount"], 0);

    let permission = node(
        HookEventName::PermissionRequest,
        HookContext {
            node: NodeHookFields {
                permission_reason: Some("Tool Bash requires approval".to_owned()),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"tool_name": "Bash", "tool_input": {}, "tool_use_id": "t1"}),
    );
    assert_eq!(permission["reason"], "Tool Bash requires approval");
    // Without a minted id the key is absent rather than invented.
    assert!(permission.get("requestId").is_none());
    let with_id = node(
        HookEventName::PermissionRequest,
        HookContext {
            node: NodeHookFields {
                request_id: Some("interaction_1".to_owned()),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"tool_name": "Bash", "tool_input": {}, "tool_use_id": "t1"}),
    );
    assert_eq!(with_id["requestId"], "interaction_1");

    let prompt = node(
        HookEventName::UserPromptSubmit,
        HookContext {
            node: NodeHookFields {
                attachments_summary: Some("1:file:/a.txt\n2:image:inline:12 chars".to_owned()),
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"prompt": "hi"}),
    );
    assert_eq!(
        prompt["attachmentsSummary"],
        "1:file:/a.txt\n2:image:inline:12 chars"
    );
    // Node leaves the key out (`undefined`) for an input without files.
    let plain = node(
        HookEventName::UserPromptSubmit,
        HookContext::default(),
        json!({"prompt": "hi"}),
    );
    assert!(plain.get("attachmentsSummary").is_none());

    let end = node(
        HookEventName::SessionEnd,
        HookContext::default(),
        json!({"reason": "clear"}),
    );
    assert_eq!(end["reason"], "close");

    let post = node(
        HookEventName::PostToolUse,
        HookContext {
            node: NodeHookFields {
                artifact_refs: vec!["/tmp/out.txt".to_owned()],
                ..NodeHookFields::default()
            },
            ..HookContext::default()
        },
        json!({"tool_name": "Bash", "tool_input": {}, "tool_response": [], "tool_use_id": "t1"}),
    );
    assert_eq!(post["artifactRefs"], json!(["/tmp/out.txt"]));
    // Node's `undefined` is an omitted key.
    let bare = node(
        HookEventName::PostToolUse,
        HookContext::default(),
        json!({"tool_name": "Bash", "tool_input": {}, "tool_response": [], "tool_use_id": "t1"}),
    );
    assert!(bare.get("artifactRefs").is_none());
}

/// The Node-only values are read by their own events only, and never in the Claude Code input.
#[test]
fn the_node_only_inputs_are_not_sent_on_other_events_or_in_the_claude_code_input() {
    use rust_cli_kernel_api::hooks::NodeHookFields;
    let context = HookContext {
        node: NodeHookFields {
            tool_calls: Some(2),
            permission_reason: Some("r".to_owned()),
            request_id: Some("interaction_1".to_owned()),
            attachments_summary: Some("1:file".to_owned()),
            ..NodeHookFields::default()
        },
        ..HookContext::default()
    };
    let other = node(
        HookEventName::PreToolUse,
        context.clone(),
        json!({"tool_name": "Bash", "tool_input": {}, "tool_use_id": "t1"}),
    );
    for key in ["toolCallCount", "reason", "requestId", "attachmentsSummary"] {
        assert!(other.get(key).is_none(), "{key}");
    }
    let event = HookEvent {
        context,
        ..HookEvent::new(
            HookEventName::Stop,
            SessionId::new("sess_1"),
            workspace(),
            json!({"stop_hook_active": false}),
        )
    };
    assert!(!build(&event, "/w").to_string().contains("toolCallCount"));
    let end = HookEvent::new(
        HookEventName::SessionEnd,
        SessionId::new("sess_1"),
        workspace(),
        json!({"reason": "clear"}),
    );
    assert_eq!(build(&end, "/w")["reason"], "clear");
}

/// SessionStart names `<provider>/<model>` when the event carries the selection, compact included.
#[test]
fn node_session_start_names_the_provider_and_model() {
    let start = node(
        HookEventName::SessionStart,
        HookContext {
            selection: Some(ModelSelection::new("zhipu", "glm-5")),
            ..HookContext::default()
        },
        json!({"source": "compact", "model": "glm-5"}),
    );
    assert_eq!(start["model"], "zhipu/glm-5");
    // The compact event carries the model name instead of a selection.
    let compact = node(
        HookEventName::SessionStart,
        HookContext {
            node: rust_cli_kernel_api::hooks::NodeHookFields {
                session_model: Some("zhipu/glm-5".to_owned()),
                ..Default::default()
            },
            ..HookContext::default()
        },
        json!({"source": "compact", "model": "glm-5"}),
    );
    assert_eq!(compact["model"], "zhipu/glm-5");
}
