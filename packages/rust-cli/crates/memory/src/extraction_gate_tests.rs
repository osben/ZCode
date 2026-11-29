use super::*;
use crate::extraction_golden::{golden, messages};

const ROOT: &str = "/storage/memories/project/memory";
const WORKSPACE: &str = "/workspace";

fn scope() -> PathScope<'static> {
    PathScope {
        root: ROOT,
        working_directory: WORKSPACE,
    }
}

#[test]
fn every_eligibility_case_equals_nodes_decision() {
    for case in golden().eligibility {
        let history = messages(&case.messages);
        let cursor = case.cursor.as_deref().map(MessageId::new);
        let decision = evaluate(&history, cursor.as_ref(), &scope());
        let (name, count, reason) = match decision {
            Decision::Run { message_count } => ("run", message_count, None),
            Decision::Skip {
                message_count,
                reason: SkipReason::DirectMemoryWrite,
            } => ("skip", message_count, Some("direct-memory-write")),
            Decision::Skip {
                message_count,
                reason: SkipReason::NoUserProse,
            } => ("skip", message_count, Some("no-user-prose")),
        };
        assert_eq!(name, case.expected.decision, "{}", case.name);
        assert_eq!(count, case.expected.message_count, "{}", case.name);
        assert_eq!(reason, case.expected.reason.as_deref(), "{}", case.name);
    }
}

#[test]
fn a_tool_result_message_is_not_a_conversation_message() {
    use rust_cli_kernel_api::message::{ContentBlock, UserMessage};
    let mut history = messages(&golden().eligibility[0].messages);
    history.push(Message::User(UserMessage {
        id: MessageId::new("result"),
        content: vec![ContentBlock::Text {
            text: "ran it".to_owned(),
        }],
        origin: UserOrigin::ToolResult {
            assistant: MessageId::new("a"),
        },
        intent: None,
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
    }));
    assert_eq!(
        evaluate(&history, None, &scope()),
        Decision::Run { message_count: 1 }
    );
}

#[test]
fn a_write_without_a_path_or_with_a_non_string_path_is_not_a_direct_write() {
    use rust_cli_kernel_api::message::AssistantMessage;
    use serde_json::json;
    let tools = [
        json!({}),
        json!({ "file_path": 4 }),
        json!({ "file_path": "" }),
    ];
    for input in tools {
        let history = vec![
            messages(&golden().eligibility[0].messages).remove(0),
            Message::Assistant(AssistantMessage {
                id: MessageId::new("a"),
                content: vec![ContentBlock::ToolUse {
                    id: rust_cli_kernel_api::ids::ToolUseId::new("t"),
                    name: "Write".to_owned(),
                    input,
                }],
                model: "m".to_owned(),
                stop_reason: None,
                usage: None,
            }),
        ];
        assert!(matches!(
            evaluate(&history, None, &scope()),
            Decision::Run { .. }
        ));
    }
}
