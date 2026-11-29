//! Fork (specs/fork-rust-nested-agents-md.md, N11): the nested AGENTS.md reminder rides the stored tool result for the model,
//! so a resumed session cuts it from the tool row's output, as a live row (which comes from the raw output) never had it.

use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
use rust_cli_kernel_api::message::{
    ContentBlock, Message, ToolResultContent, UserMessage, UserOrigin,
};
use serde_json::{Value, json};

use super::{Followup, Projection, assistant, user, view};

const REMINDER: &str = "<system-reminder>\n[nested-agents-md path=\"/w/pkg/AGENTS.md\" bytes=3]\nintro\nInstructions from: pkg/AGENTS.md\nabc\n</system-reminder>";

fn history(text: &str) -> Vec<Message> {
    vec![
        user("msg_u1", "read it"),
        assistant(
            "msg_a1",
            vec![ContentBlock::ToolUse {
                id: ToolUseId::new("toolu_read"),
                name: "Read".into(),
                input: json!({"file_path": "/w/pkg/a.ts"}),
            }],
        ),
        Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: MessageId::new("msg_r1"),
            content: vec![ContentBlock::ToolResult {
                tool_use_id: ToolUseId::new("toolu_read"),
                content: vec![ToolResultContent::Text { text: text.into() }],
                is_error: false,
            }],
            origin: UserOrigin::ToolResult {
                assistant: MessageId::new("msg_a1"),
            },
        }),
        assistant(
            "msg_a2",
            vec![ContentBlock::Text {
                text: "done".into(),
            }],
        ),
    ]
}

fn output_text(projection: &Projection) -> Value {
    let rows: Vec<_> = projection
        .rows
        .iter()
        .filter(|row| row["kind"] == "toolCall")
        .collect();
    let [row] = rows.as_slice() else {
        panic!("one tool row: {rows:?}");
    };
    row["output"]["text"].clone()
}

#[test]
fn a_resumed_tool_row_shows_the_tool_output_without_the_reminder() {
    let with = format!("1\tfile text\n\n{REMINDER}");
    let cold = Projection::from_view(&view(history(&with)), Followup::Queue, Vec::new());
    assert_eq!(output_text(&cold), "1\tfile text");
}

#[test]
fn a_result_without_a_reminder_is_shown_as_it_is() {
    let plain = Projection::from_view(&view(history("1\tfile text")), Followup::Queue, Vec::new());
    assert_eq!(output_text(&plain), "1\tfile text");
    // A reminder that is not the last block (a hook's, or text the file contains) is not ours to cut.
    let hook = "1\tfile text\n\n<system-reminder>\nhook says\n</system-reminder>";
    let kept = Projection::from_view(&view(history(hook)), Followup::Queue, Vec::new());
    assert_eq!(output_text(&kept), hook);
}
