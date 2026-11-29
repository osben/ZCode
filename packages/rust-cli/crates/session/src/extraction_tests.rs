//! Fork (project memory, slice 4): the actor's side of the extraction (specs/fork-rust-project-memory.md section 6.4). The memory
//! agent is a double that hands every job to the test and ends it when the test says so, so the order of events is the test's.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::memory_agent::{
    ExtractionJob, ExtractionOutcome, ProjectMemoryAgents, UsageSink,
};
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::session_api::{EndReason, SessionHandle};
use rust_cli_kernel_api::testing::{ScriptedModel, text_response};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::test_support::{Built, Setup, finished, submit, until};

/// A job the double received: the test ends it with `end`.
struct Started {
    job: ExtractionJob,
    cancel: CancellationToken,
    usage: Arc<dyn UsageSink>,
    end: oneshot::Sender<ExtractionOutcome>,
}

struct Agents {
    root: Mutex<Option<String>>,
    jobs: mpsc::UnboundedSender<Started>,
}

#[async_trait]
impl ProjectMemoryAgents for Agents {
    async fn root(&self, _session: &SessionId) -> Option<String> {
        self.root.lock().unwrap().clone()
    }

    async fn extract(
        &self,
        job: ExtractionJob,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> ExtractionOutcome {
        let (end, ended) = oneshot::channel();
        let started = Started {
            job,
            cancel,
            usage,
            end,
        };
        if self.jobs.send(started).is_err() {
            return ExtractionOutcome::Error;
        }
        // A close cancels the token and the double still waits for the test: the session must wait for it too.
        ended.await.unwrap_or(ExtractionOutcome::Aborted)
    }
}

const ROOT: &str = "/data/memories/projects/p-1/memory";

async fn built(
    replies: usize,
    root: Option<&str>,
) -> (Built, Arc<Agents>, mpsc::UnboundedReceiver<Started>) {
    let model = Arc::new(ScriptedModel::new(
        (0..replies)
            .map(|n| text_response(&[&format!("reply {n}")]))
            .collect(),
    ));
    let (jobs, started) = mpsc::unbounded_channel();
    let agents = Arc::new(Agents {
        root: Mutex::new(root.map(str::to_owned)),
        jobs,
    });
    let mut setup = Setup::new(model);
    setup.memory_agents = Some(agents.clone());
    (setup.build().await, agents, started)
}

async fn turn(built: &Built, id: &str, text: &str) {
    let mut events = built.session.subscribe(None);
    built.session.send(submit(id, text)).await;
    until(&mut events, finished).await;
    // The request is answered after the actor left the turn's end, so the schedule decision has been made.
    built.session.view().await.unwrap();
}

async fn next(started: &mut mpsc::UnboundedReceiver<Started>) -> Started {
    tokio::time::timeout(std::time::Duration::from_secs(5), started.recv())
        .await
        .expect("a job within five seconds")
        .expect("the double is alive")
}

fn texts(messages: &[Message]) -> usize {
    messages.len()
}

#[tokio::test]
async fn a_successful_turn_starts_one_extraction_over_the_history_it_ended_with() {
    let (built, _agents, mut started) = built(2, Some(ROOT)).await;
    turn(&built, "c1", "remember to use tabs always").await;
    let first = next(&mut started).await;
    assert_eq!(first.job.root, ROOT);
    assert_eq!(first.job.session, SessionId::new("sess_1"));
    assert_eq!(first.job.message_count, 2);
    assert!(matches!(
        first.job.history.last(),
        Some(Message::Assistant(_))
    ));
    assert_eq!(first.job.view.workspace.root.as_str(), "/work");
    assert!(!first.cancel.is_cancelled());
    first.end.send(ExtractionOutcome::Success).unwrap();
    // The next turn counts only what the cursor has not passed.
    turn(&built, "c2", "also never use semicolons here").await;
    let second = next(&mut started).await;
    assert_eq!(second.job.message_count, 2);
    assert_eq!(texts(&second.job.history), 4);
    second.end.send(ExtractionOutcome::Success).unwrap();
}

#[tokio::test]
async fn no_root_no_agents_or_no_prose_start_nothing() {
    // No root: the gate of the session is closed.
    let (built_without_root, _agents, mut started) = built(1, None).await;
    turn(&built_without_root, "c1", "remember to use tabs always").await;
    assert!(started.try_recv().is_err());
    // Two words are not enough prose: the scheduler skips without a job.
    let (built_short, _agents, mut started) = built(1, Some(ROOT)).await;
    turn(&built_short, "c1", "two words").await;
    assert!(started.try_recv().is_err());
    // No port at all (the TUI and `-p`).
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["ok"])]));
    let plain = Setup::new(model).build().await;
    turn(&plain, "c1", "remember to use tabs always").await;
}

#[tokio::test]
async fn turns_during_a_run_leave_only_the_latest_snapshot_and_a_failed_run_does_not_move_the_cursor()
 {
    let (built, _agents, mut started) = built(3, Some(ROOT)).await;
    turn(&built, "c1", "remember to use tabs always").await;
    let first = next(&mut started).await;
    assert_eq!(first.job.message_count, 2);
    turn(&built, "c2", "also never use semicolons here").await;
    turn(&built, "c3", "and prefer plain functions please").await;
    assert!(started.try_recv().is_err(), "one run at a time");
    first.end.send(ExtractionOutcome::Error).unwrap();
    // Only the latest snapshot runs, and the cursor never moved: it counts the whole history.
    let latest = next(&mut started).await;
    assert_eq!(latest.job.message_count, 6);
    assert_eq!(texts(&latest.job.history), 6);
    latest.end.send(ExtractionOutcome::Success).unwrap();
    built.session.view().await.unwrap();
    assert!(
        started.try_recv().is_err(),
        "the middle snapshot was replaced"
    );
}

#[tokio::test]
async fn a_close_cancels_the_run_drops_the_waiting_snapshot_and_waits_for_the_task() {
    let (built, _agents, mut started) = built(2, Some(ROOT)).await;
    turn(&built, "c1", "remember to use tabs always").await;
    let first = next(&mut started).await;
    turn(&built, "c2", "also never use semicolons here").await;
    let close = async { built.session.close(EndReason::PromptInputExit).await };
    tokio::pin!(close);
    tokio::select! {
        () = first.cancel.cancelled() => {}
        _ = &mut close => panic!("the close ended before the run was cancelled"),
    }
    // The double has not ended: the close keeps waiting for it (a negative probe, it can only fail if the close ends early).
    let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut close).await;
    assert!(early.is_err(), "the close ended with the run still going");
    first.end.send(ExtractionOutcome::Aborted).unwrap();
    close.await;
    assert!(
        started.try_recv().is_err(),
        "the waiting snapshot was dropped"
    );
}

#[tokio::test]
async fn the_usage_rows_of_a_run_go_through_the_actor() {
    use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
    use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
    use rust_cli_kernel_api::side_request::SideSource;
    let (built, _agents, mut started) = built(1, Some(ROOT)).await;
    turn(&built, "c1", "remember to use tabs always").await;
    let first = next(&mut started).await;
    let call = ModelCall::new(
        rust_cli_kernel_api::ids::MessageId::new("call_extract"),
        QuerySource::Side(SideSource::ProjectMemoryExtract),
        ModelSelection::new("p", "m"),
        1,
        2,
        CallStatus::Completed,
    );
    first.usage.record(call).await;
    let stored = built
        .store
        .facts(&SessionId::new("sess_1"))
        .into_iter()
        .filter(|fact| {
            matches!(fact, rust_cli_kernel_api::store::Fact::ModelCalled { call }
                if call.source == QuerySource::Side(SideSource::ProjectMemoryExtract))
        })
        .count();
    assert_eq!(stored, 1);
    first.end.send(ExtractionOutcome::Success).unwrap();
}
