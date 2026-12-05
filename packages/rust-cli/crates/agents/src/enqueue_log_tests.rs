//! The enqueue lines the E2E case `subagent-compact-delivery` reads: the event name, the session, a command id that is
//! unique per enqueue and the Agent call the child came from.

use std::sync::{Mutex, OnceLock};

use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::ids::{AgentId, SessionId};
use tracing::field::{Field, Visit};

use super::{message, notice};

type Line = std::collections::BTreeMap<String, String>;

/// One global recorder: a call site caches its interest per process, so a scoped subscriber races with the other tests.
/// Every test reads its own lines by session id.
static LINES: OnceLock<Mutex<Vec<Line>>> = OnceLock::new();

fn lines() -> &'static Mutex<Vec<Line>> {
    LINES.get_or_init(Mutex::default)
}

struct Recorder;

#[derive(Default)]
struct Fields(Line);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for Recorder {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        lines().lock_unpoisoned().push(fields.0);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn lines_of(session: &SessionId) -> Vec<Line> {
    let _ = tracing::subscriber::set_global_default(Recorder);
    lines()
        .lock_unpoisoned()
        .iter()
        .filter(|line| line.get("session").map(String::as_str) == Some(session.as_str()))
        .cloned()
        .collect()
}

fn install() {
    let _ = tracing::subscriber::set_global_default(Recorder);
}

#[test]
fn a_notice_line_carries_the_session_the_agent_call_and_a_unique_command() {
    install();
    let session = SessionId::new("enqueue_notice");
    notice(
        &session,
        &AgentId::new("agent_1"),
        Some("toolu_launch_1"),
        1,
    );
    notice(&session, &AgentId::new("agent_2"), None, 2);
    let taken = lines_of(&session);
    assert_eq!(taken.len(), 2);
    assert_eq!(
        taken[0]["event"],
        "background_task.notification.runtime_enqueued"
    );
    assert_eq!(taken[0]["agentId"], "agent_1");
    assert_eq!(taken[0]["parentToolCallId"], "toolu_launch_1");
    assert!(!taken[1].contains_key("parentToolCallId"));
    assert_ne!(taken[0]["commandId"], taken[1]["commandId"]);
}

#[test]
fn a_message_line_carries_the_response_the_length_and_a_command_apart_from_the_notices() {
    install();
    let session = SessionId::new("enqueue_message");
    message(
        &session,
        &AgentId::new("agent_1"),
        Some("toolu_launch_1"),
        1,
        ("response_7", 43),
    );
    notice(&session, &AgentId::new("agent_1"), None, 1);
    let taken = lines_of(&session);
    assert_eq!(taken.len(), 2);
    assert_eq!(taken[0]["event"], "subagent.response.runtime_enqueued");
    assert_eq!(taken[0]["parentToolCallId"], "toolu_launch_1");
    assert_eq!(taken[0]["responseId"], "response_7");
    assert_eq!(taken[0]["messageLength"], "43");
    // The same number in two queues of the channel still gives two different command ids.
    assert_ne!(taken[0]["commandId"], taken[1]["commandId"]);
}
