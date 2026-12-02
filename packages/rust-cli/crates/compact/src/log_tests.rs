//! The run-log lines of a compaction (specs/fork-rust-compaction-context-order.md, "Run log events"): Node's names per
//! trigger, with the session id and the lifecycle status.

use std::sync::{Arc, Mutex, OnceLock};

use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::message::CompactTrigger;
use rust_cli_kernel_api::testing::{FakeTool, ListTools};
use tokio_util::sync::CancellationToken;
use tracing::field::{Field, Visit};

use crate::engine::Engine;
use crate::test_support::{
    FakeFileStates, Reply, ScriptedRunner, human, ports_with_files, request, tool_round,
};

/// A call site caches its interest per process, so a scoped subscriber races with the other tests of the crate. One global
/// recorder, read by session id, avoids that.
static LINES: OnceLock<Mutex<Vec<(String, String, String)>>> = OnceLock::new();

fn lines() -> &'static Mutex<Vec<(String, String, String)>> {
    LINES.get_or_init(Mutex::default)
}

/// Keeps `(event, session, status)` of every event with an `event` field.
struct Recorder;

#[derive(Default)]
struct Fields {
    event: String,
    session: String,
    status: String,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event" => self.event = value.to_owned(),
            "session" => self.session = value.to_owned(),
            "status" => self.status = value.to_owned(),
            _ => {}
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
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
        if !fields.event.is_empty() {
            lines()
                .lock_unpoisoned()
                .push((fields.event, fields.session, fields.status));
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

async fn run(trigger: CompactTrigger, session: &SessionId) -> Vec<(String, String, String)> {
    let _ = tracing::subscriber::set_global_default(Recorder);
    let runner = ScriptedRunner::new(vec![Reply::Text("<summary>S</summary>".to_owned())]);
    let read = Arc::new(FakeTool::new("Read", true, "1\talpha"));
    let ports = ports_with_files(
        runner,
        Arc::new(ListTools(vec![read])),
        FakeFileStates::with(&["/Users/dev/project/a.txt"]),
    );
    let mut history = vec![human("u1", "go")];
    history.extend(tool_round(1, "Read", "/Users/dev/project/a.txt"));
    history.push(human("u2", "next"));
    let mut compact = request(history, trigger);
    compact.session = session.clone();
    Engine { ports: &ports }
        .run(&compact, true, &CancellationToken::new(), None)
        .await
        .unwrap();
    let all = lines().lock_unpoisoned();
    all.iter()
        .filter(|line| line.1 == session.as_str())
        .cloned()
        .collect()
}

/// Node writes `compact.*` for `/compact`, `compact.auto.*` and `compact.reactive.*`, a started line and a completed one,
/// both with the session id. The E2E case reads them to order a compaction against the deliveries around it.
#[tokio::test]
async fn each_trigger_writes_node_s_started_and_completed_lines() {
    for (trigger, started, completed) in [
        (
            CompactTrigger::Manual,
            "compact.started",
            "compact.completed",
        ),
        (
            CompactTrigger::Auto,
            "compact.auto.started",
            "compact.auto.completed",
        ),
        (
            CompactTrigger::Reactive,
            "compact.reactive.started",
            "compact.reactive.completed",
        ),
    ] {
        // One session per trigger: the recorder is global and keeps every line.
        let session = SessionId::new(format!("log_tests_{started}"));
        assert_eq!(
            run(trigger, &session).await,
            [
                (
                    started.to_owned(),
                    session.as_str().to_owned(),
                    "started".to_owned()
                ),
                (
                    completed.to_owned(),
                    session.as_str().to_owned(),
                    "completed".to_owned()
                ),
            ]
        );
    }
}
