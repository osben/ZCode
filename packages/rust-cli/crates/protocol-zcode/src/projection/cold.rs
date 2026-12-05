//! 冷投影：从会话视图（已提交的消息）重建行。没有事件的时间，行的时间取会话的创建时间；回合以真人输入为界。

use rust_cli_kernel_api::message::{ContentBlock, Message, SystemMessage, UserOrigin};
use rust_cli_kernel_api::session_api::{SequencedEvent, SessionView};
use rust_cli_kernel_api::user_input::INTERRUPT_TEXTS;

use super::{Projection, state::Phase, tool_key};

/// The display a stored RespondToCoordinator reply reads back to (Node's `respond_to_coordinator` display). A stored
/// result keeps only its text, so the status is read from the reply text (`agents` `respond.rs` `reply_text`); any
/// other text has no display.
fn cold_display(text: &str) -> serde_json::Value {
    let Some(rest) = text.strip_prefix("Response ") else {
        return serde_json::Value::Null;
    };
    let Some((response_id, tail)) = rest.split_once(' ') else {
        return serde_json::Value::Null;
    };
    if !response_id.starts_with("response_") {
        return serde_json::Value::Null;
    }
    let status = if tail.starts_with("was queued for the coordinator.") {
        "success"
    } else if tail.starts_with("failed to queue for the coordinator.") {
        "failed"
    } else {
        return serde_json::Value::Null;
    };
    serde_json::json!({ "kind": "respond_to_coordinator", "status": status })
}

#[cfg(test)]
#[path = "cold_tests.rs"]
mod tests;

/// 从视图的消息建行；阶段按最后一个回合与 `running` 定。
pub(super) fn rows(projection: &mut Projection, view: &SessionView) {
    let at = view.meta.created_at_ms;
    let mut out = Vec::new();
    let mut turns = 0u64;
    let mut interrupted = false;
    // Fork: the last assistant message ended its turn (no tool call waits for a result), so a
    // notification after it opened a turn of its own instead of joining a tool boundary.
    let mut turn_ended = true;
    // Fork: the current turn was opened by notifications and no assistant message followed yet, so
    // the next notification is part of the same batch (each notification is its own message).
    let mut notice_batch = false;
    // Fork: a typed input opens a turn; the stored model of a turn's first reply draws Node's switch divider.
    let opens_turn = |message: &Message| {
        matches!(message, Message::User(user) if user.origin == UserOrigin::Human
            && !INTERRUPT_TEXTS.contains(&super::text_of(&user.content).as_str()))
    };
    // Fork: a turn still running keeps the id its live events carry (SessionView::running_turn), so the events that
    // follow a rebuild land on the rebuilt turn instead of drawing a second reply and leaving its header running.
    let running = view
        .running_turn
        .as_ref()
        .filter(|_| view.running)
        .zip(last_opening(&view.messages));
    let turn_id = |index: usize, user: &str, turns: u64| match running {
        Some((turn, last)) if last == index => turn.as_str().to_owned(),
        _ => format!("{user}:turn:{turns}"),
    };
    // Fork (D2): the user message of the turn being projected; its stored screenshot goes before the turn closes.
    let mut anchor: Option<String> = None;
    // Fork: a selection side chat inherits its parent's history for the model only; the pane starts after the boundary
    // reminder (Node marks the inherited rows hidden; specs/fork-rust-selection-side-chat.md). A side chat of a side chat
    // inherits its parent's boundary too: the last one ends the inherited part.
    let inherited = view
        .messages
        .iter()
        .rposition(|message| {
            matches!(message, Message::Attachment(attachment)
                if attachment.source == rust_cli_kernel_api::store::SELECTION_SIDE_CHAT_SOURCE)
        })
        .map_or(0, |boundary| boundary + 1);
    for (index, message) in view.messages.iter().enumerate().skip(inherited) {
        match message {
            // Fork (9.63): a workflow record with its launch metadata is a turn of its own (Node's cold hydration opens
            // it as the live projection did): the turn before it closes, and it settles at once.
            Message::User(user) if super::rows::workflow_launch_of(user).is_some() => {
                if projection.turn.is_some() {
                    flush_screenshots(projection, &mut anchor, view, at, &mut out);
                    projection.close_cold_turn(interrupted, at, &mut out);
                }
                interrupted = false;
                notice_batch = false;
                turn_ended = true;
                projection.message(message, at, 0, &mut out);
            }
            Message::User(user) if opening(message, turn_ended) && !is_notice(message) => {
                if projection.turn.is_some() {
                    flush_screenshots(projection, &mut anchor, view, at, &mut out);
                    projection.close_cold_turn(interrupted, at, &mut out);
                }
                interrupted = false;
                notice_batch = false;
                turns += 1;
                turn_ended = false;
                let turn = turn_id(index, user.id.as_str(), turns);
                anchor = Some(user.id.as_str().to_owned());
                // Fork: the stored submitting command, so the App settles its pending command after a restart.
                let command = view.commands.get(&user.id).map(|c| c.as_str().to_owned());
                let model = super::model_change::cold_turn_model(view, index, opens_turn);
                // Fork: the ACP reset divider of this turn goes before its header, as Node's cold merge places it.
                projection.cold_context_reset(user.id.as_str(), &turn, at, &mut out);
                projection.start_turn(&turn, command, model, at, 0, &mut out);
                // Fork: a SessionStart dispatch waited for this turn (HK-UP-01 Design 7, Node's pending SessionStart
                // rows): its row goes before the turn's input, where the live flush reported it.
                for record in view.hook_invocations.iter().filter(|record| {
                    record.anchor_message.as_ref() == Some(&user.id)
                        && record.invocation.hook_event
                            == rust_cli_kernel_api::hooks::HookEventName::SessionStart
                }) {
                    projection.cold_hook_invocation(&record.invocation, at, &mut out);
                }
                projection.message(message, at, 0, &mut out);
                // Fork: the stored pin of a typed input (specs/fork-rust-feedback-and-pins.md).
                cold_marks(projection, view, message);
                // Fork: this turn's other stored hook dispatches follow their input's row (HK-UP-01 Design 7),
                // anchored by the user message, like the live order; a dispatch without a stored anchor never
                // reaches here.
                for record in view.hook_invocations.iter().filter(|record| {
                    record.anchor_message.as_ref() == Some(&user.id)
                        && record.invocation.hook_event
                            != rust_cli_kernel_api::hooks::HookEventName::SessionStart
                }) {
                    projection.cold_hook_invocation(&record.invocation, at, &mut out);
                }
            }
            Message::User(user) if opening(message, turn_ended) => {
                if projection.turn.is_some() {
                    flush_screenshots(projection, &mut anchor, view, at, &mut out);
                    projection.close_cold_turn(interrupted, at, &mut out);
                }
                interrupted = false;
                turns += 1;
                turn_ended = false;
                let turn = turn_id(index, user.id.as_str(), turns);
                anchor = Some(user.id.as_str().to_owned());
                let model = super::model_change::cold_turn_model(view, index, opens_turn);
                projection.start_turn(&turn, None, model, at, 0, &mut out);
                projection.message(message, at, 0, &mut out);
                notice_batch = true;
            }
            Message::User(user)
                if notice_batch && super::rows::is_task_notification(&user.origin) =>
            {
                projection.message(message, at, 0, &mut out);
            }
            Message::User(user) => {
                if INTERRUPT_TEXTS.contains(&super::text_of(&user.content).as_str()) {
                    interrupted = true;
                }
                // Fork: a notification merged into this turn still settles the calls it names (background_result.rs).
                if super::rows::is_task_notification(&user.origin) {
                    let text = super::text_of(&user.content);
                    projection.remember_notified(&text);
                    projection.settle_notified_tools(&text, at, &mut out);
                }
                // 工具结果：给对应的工具行结果。
                for block in &user.content {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = block
                    {
                        // Fork: a nested AGENTS.md reminder rides the stored result for the model; the row is the
                        // tool's own output (specs/fork-rust-nested-agents-md.md, N11).
                        let content =
                            rust_cli_kernel_api::nested_instructions::strip_content(content);
                        let output = rust_cli_kernel_api::tool::ToolOutput {
                            content: content.clone(),
                            is_error: *is_error,
                            // Fork (9.62, DWL-05): a completed call's stored display (Node's hydration restores
                            // `metadata.display`); an error result has none, as in Node.
                            display: view
                                .tool_displays
                                .get(tool_use_id)
                                .filter(|_| !*is_error)
                                .cloned()
                                .unwrap_or_else(|| cold_display(&super::text_of_result(&content))),
                        };
                        let event = SequencedEvent {
                            seq: 0,
                            event: rust_cli_kernel_api::session_api::KernelEvent::ToolDone {
                                tool_use: tool_use_id.clone(),
                                output,
                            },
                            revision: projection.revision,
                        };
                        if projection
                            .index
                            .contains_key(&tool_key(tool_use_id.as_str()))
                        {
                            projection.apply(&event, at);
                        }
                    }
                }
            }
            Message::Assistant(assistant) => {
                notice_batch = false;
                turn_ended = ends_turn(assistant);
                projection.message(message, at, 0, &mut out);
                // Fork: the stored like and pin of the reply (specs/fork-rust-feedback-and-pins.md).
                cold_marks(projection, view, message);
                // Fork: the stored goal verifications that followed this message (projection/goal_verify.rs).
                if let Some(goal) = &view.goal {
                    for item in goal.verifications.iter().filter(|item| {
                        item.anchor_message.as_deref() == Some(assistant.id.as_str())
                    }) {
                        projection.verified(&goal.target, item, &mut out);
                    }
                }
            }
            Message::System(SystemMessage::Interrupted { .. }) => interrupted = true,
            // Fork: a stored compaction shows as its timeline marker (projection/markers.rs).
            Message::System(SystemMessage::CompactBoundary(boundary)) => {
                projection.compacted(boundary.trigger, boundary.pre_tokens, at, &mut out);
            }
            // 附件不投成行（P1）; fork: an absorbed steer is a guided user row of the current turn (rows.rs).
            Message::Attachment(_) => {
                projection.message(message, at, 0, &mut out);
                // Fork: the stored pin of a guide sent mid-turn.
                cold_marks(projection, view, message);
            }
        }
    }
    projection.seed_turn_model(turns);
    // Fork: a rewind past a turn forgets its ACP context-reset divider.
    let present: std::collections::HashSet<String> = view
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(user.id.as_str().to_owned()),
            _ => None,
        })
        .collect();
    projection.retain_context_resets(&present);
    // Fork: a verification whose anchor message is not in the active history shows at the end.
    if let Some(goal) = &view.goal {
        for item in &goal.verifications {
            let key = format!("goal_verify:{}_{}", goal.target, item.iteration);
            if !projection.index.contains_key(&key) {
                projection.verified(&goal.target, item, &mut out);
            }
        }
    }
    if projection.turn.is_some() {
        if view.running {
            projection.phase = Phase::Running;
        } else {
            flush_screenshots(projection, &mut anchor, view, at, &mut out);
            projection.close_cold_turn(interrupted, at, &mut out);
        }
    }
}

/// Fork: the stored like and pin of `message` go on the rows its projection just drew.
fn cold_marks(projection: &mut super::Projection, view: &SessionView, message: &Message) {
    if let Some(marks) = view.marks.get(message.id()) {
        projection.cold_marks(message.id().as_str(), marks);
    }
}

/// Fork (D2): the stored screenshots of the turn anchored to `anchor`, before the turn closes.
fn flush_screenshots(
    projection: &mut super::Projection,
    anchor: &mut Option<String>,
    view: &SessionView,
    at: u64,
    out: &mut Vec<serde_json::Value>,
) {
    if let Some(anchor) = anchor.take() {
        projection.cold_browser_screenshots(&anchor, &view.browser_screenshots, at, 0, out);
    }
}

/// Fork: the stored message opens a turn: a typed input, or a task notification after a reply that ended its turn
/// (one that follows a tool boundary joins the running turn). The same rule finds the running turn's opening.
fn opening(message: &Message, turn_ended: bool) -> bool {
    match message {
        Message::User(user) if user.origin == UserOrigin::Human => {
            !INTERRUPT_TEXTS.contains(&super::text_of(&user.content).as_str())
        }
        Message::User(user) => turn_ended && super::rows::is_task_notification(&user.origin),
        _ => false,
    }
}

fn is_notice(message: &Message) -> bool {
    matches!(message, Message::User(user) if super::rows::is_task_notification(&user.origin))
}

/// A reply without tool calls ends its turn.
fn ends_turn(assistant: &rust_cli_kernel_api::message::AssistantMessage) -> bool {
    !assistant
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
}

/// Fork (specs/fork-rust-activity-summary.md, rule 5): the time (ms) of the last real user input of a stored history,
/// from its input intent (`admittedAt`); the session's creation time when that input has no intent (a TUI or CLI
/// input). `None` when the history holds no real input. Stored messages carry no time of their own.
pub(crate) fn last_input_at(view: &SessionView) -> Option<u64> {
    let admitted_at = |intent: Option<&rust_cli_kernel_api::input_intent::InputIntent>| {
        intent
            .and_then(|intent| intent.get("admittedAt"))
            .and_then(serde_json::Value::as_u64)
    };
    // A steer absorbed into a running turn is a guided real input row too (projection/rows.rs).
    let admitted = view
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::User(user)
                if user.origin == UserOrigin::Human
                    && !INTERRUPT_TEXTS.contains(&super::text_of(&user.content).as_str())
                    && super::rows::workflow_launch_of(user).is_none() =>
            {
                Some(admitted_at(user.intent.as_deref()))
            }
            Message::Attachment(attachment)
                if rust_cli_kernel_api::hooks::queued_command::guided(attachment).is_some() =>
            {
                let intent = rust_cli_kernel_api::hooks::queued_command::intent(attachment);
                Some(admitted_at(intent.as_ref()))
            }
            _ => None,
        })?;
    Some(admitted.unwrap_or(view.meta.created_at_ms))
}

/// The index of the message that opens the last turn, by the same rule as [`rows`].
fn last_opening(messages: &[Message]) -> Option<usize> {
    let mut turn_ended = true;
    let mut last = None;
    for (index, message) in messages.iter().enumerate() {
        if opening(message, turn_ended) {
            last = Some(index);
            turn_ended = false;
        } else if let Message::Assistant(assistant) = message {
            turn_ended = ends_turn(assistant);
        }
    }
    last
}

impl Projection {
    fn close_cold_turn(&mut self, interrupted: bool, at: u64, out: &mut Vec<serde_json::Value>) {
        let Some(turn) = self.turn.as_ref().map(|turn| turn.id.clone()) else {
            return;
        };
        let outcome = if interrupted {
            rust_cli_kernel_api::session_api::TurnOutcome::Interrupted
        } else {
            rust_cli_kernel_api::session_api::TurnOutcome::Success
        };
        self.finish_turn(&turn, &outcome, None, at, out);
    }
}
