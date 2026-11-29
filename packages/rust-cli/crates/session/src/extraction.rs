//! Fork (desktop App): the project memory extraction after a successful turn (specs/fork-rust-project-memory.md, slice 4; Node
//! `scheduleProjectMemoryExtraction`).
//!
//! The actor owns one [`Scheduler`] per session: what runs, the one snapshot that waits and the cursor. A successful main turn
//! takes a snapshot (the history up to its last message, the model it ran on, the view of the session) and offers it; the scheduler
//! says whether a run starts now. The run is a detached task, not the actor's `job`: it never makes the session busy, holds no
//! queue and shows no row. Its end comes back to the actor as one more arm of the loop, and only the actor moves the cursor or starts
//! the waiting snapshot. A close cancels the run, drops the waiting one, and the actor does not release the session until the
//! task has ended, so nothing of the run outlives the session.
//!
//! ```text
//! turn ends (success or a prevented Stop hook, main turn with a reply, not an ACP turn)
//!   actor: root = agents.root(session)           none: no extraction
//!   actor: copy read state, shell dir, turn model  taken now, as Node takes them at scheduling
//!   actor: scheduler.schedule(snapshot)          running: the snapshot replaces the waiting one
//!     idle -> judge now: skip moves the cursor on; run -> spawn task
//!   task:  agents.extract(job, usage, cancel)    <= 5 requests, usage row per request through the actor
//!   actor: Next::Extraction(outcome)             scheduler.finished(status): cursor on success only, then the next
//!   close: scheduler.shutdown()                  cancel, drop waiting; the loop waits for the task before it exits
//! ```

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::ids::RunId;
use rust_cli_kernel_api::memory_agent::{
    ExtractionJob, ExtractionOutcome, ReadStateCopy, UsageSink,
};
use rust_cli_kernel_api::metering::ModelCall;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::session_ops::RunView;
use rust_cli_memory::{Run, Scheduler, Snapshot, Status};
use tokio::sync::{mpsc, oneshot};

use crate::actor::{Actor, Request};

/// What a snapshot carries for the run beside the history.
pub(crate) struct Payload {
    run: RunId,
    view: RunView,
    /// The model of the turn that ended, not the one chosen after it.
    selection: ModelSelection,
    /// Main's shell directory when the extraction was scheduled.
    working_directory: String,
    /// The copy of Main's read state made at scheduling; a snapshot that is replaced or dropped frees it.
    read_state: Arc<ReadStateCopy>,
}

/// The per-session state: the scheduler and the task of the run that is going.
#[derive(Default)]
pub(crate) struct Extraction {
    scheduler: Scheduler<Payload>,
    task: Option<rust_cli_base::Task<ExtractionOutcome>>,
}

impl Extraction {
    /// The scheduler holds a running slot or a waiting snapshot, or the task of a run has not ended.
    pub(crate) fn pending(&self) -> bool {
        self.task.is_some() || self.scheduler.has_pending_work()
    }
}

/// The end of the run; pending while there is none.
pub(crate) async fn extraction_done(
    extraction: &mut Extraction,
) -> Result<ExtractionOutcome, rust_cli_base::TaskError> {
    match &mut extraction.task {
        Some(task) => task.await,
        None => std::future::pending().await,
    }
}

/// The usage rows of the run, written by the actor like the sampling call's: attributed to the session, in a batch of their own. The
/// actor lives until the run has ended, so the row of a request that ends after the close began is still written (Node records it
/// before the abort check).
pub(crate) struct ActorUsage {
    requests: mpsc::WeakSender<Request>,
}

impl ActorUsage {
    pub(crate) fn new(requests: &mpsc::WeakSender<Request>) -> Self {
        Self {
            requests: requests.clone(),
        }
    }
}

#[async_trait]
impl UsageSink for ActorUsage {
    async fn record(&self, call: ModelCall) {
        let Some(requests) = self.requests.upgrade() else {
            return;
        };
        let (reply, answer) = oneshot::channel();
        let request = Request::RecordModelCall {
            call: Box::new(call),
            reply,
            kept: true,
        };
        if requests.send(request).await.is_err() {
            return;
        }
        if let Ok(Err(reason)) = answer.await {
            tracing::warn!(%reason, "a memory extraction usage row was not stored");
        }
    }
}

impl Actor {
    /// A main turn ended with success. Node schedules unless the turn was an external agent's; a subagent or workflow child has no
    /// project root (the port answers none for it).
    pub(crate) async fn schedule_extraction(
        &mut self,
        run: Option<RunId>,
        selection: ModelSelection,
    ) {
        let Some(agents) = self.deps.memory_agents.clone() else {
            return;
        };
        // The turn's own model decides: an external agent's turn feeds no extraction, whatever is selected afterwards.
        if self.closing.is_some() || self.shutting_down || selection.external_agent().is_some() {
            return;
        }
        let Some(run) = run else {
            return;
        };
        let Some(boundary) = self.messages.last().map(|message| message.id().clone()) else {
            return;
        };
        let Some(root) = agents.root(&self.meta.id).await else {
            return;
        };
        // Node `runtime.workingDirectory`: Main's shell directory now (a Bash `cd` moved it), not the workspace root.
        let working_directory = rust_cli_kernel_api::env_shell::current_dir(
            self.deps.machines.primary_machine().shell().as_ref(),
            &self.meta.workspace,
            &self.meta.id,
        )
        .await
        .as_str()
        .to_owned();
        let snapshot = Snapshot {
            boundary,
            messages: self.messages.clone(),
            root,
            working_directory: working_directory.clone(),
            payload: Payload {
                run,
                view: self.run_view(),
                selection,
                working_directory,
                read_state: Arc::new(agents.copy_read_state(&self.meta.id)),
            },
        };
        if let Some(next) = self.extraction.scheduler.schedule(snapshot) {
            self.start_extraction(next);
        }
    }

    fn start_extraction(&mut self, run: Run<Payload>) {
        let Some(agents) = self.deps.memory_agents.clone() else {
            return;
        };
        let Run {
            snapshot,
            message_count,
            cancel,
        } = run;
        let job = ExtractionJob {
            session: self.meta.id.clone(),
            run: snapshot.payload.run,
            root: snapshot.root,
            history: snapshot.messages,
            view: snapshot.payload.view,
            selection: snapshot.payload.selection,
            message_count,
            working_directory: snapshot.payload.working_directory,
            read_state: snapshot.payload.read_state,
        };
        let usage: Arc<dyn UsageSink> = Arc::new(ActorUsage {
            requests: self.asks.clone(),
        });
        self.extraction.task = Some(self.deps.spawner.spawn("memory-extraction", async move {
            agents.extract(job, usage, cancel).await
        }));
    }

    /// The run ended (or its task did not): the scheduler moves the cursor on success and starts the waiting snapshot.
    pub(crate) fn on_extraction_done(
        &mut self,
        done: Result<ExtractionOutcome, rust_cli_base::TaskError>,
    ) {
        self.extraction.task = None;
        let status = match done {
            Ok(ExtractionOutcome::Success) => Status::Success,
            Ok(ExtractionOutcome::Aborted) => Status::Aborted,
            Ok(ExtractionOutcome::Error) => Status::Error,
            Err(error) => {
                tracing::warn!(%error, "a memory extraction task ended without a result");
                Status::Error
            }
        };
        if let Some(next) = self.extraction.scheduler.finished(status) {
            self.start_extraction(next);
        }
    }

    /// The session closes or the process shuts down: the run is cancelled and nothing else starts.
    pub(crate) fn shutdown_extraction(&mut self) {
        self.extraction.scheduler.shutdown();
    }

    /// A run is going or a snapshot waits (Node `hasPendingWork`, which keeps the session resident). The session is not released
    /// before this is over.
    pub(crate) fn extraction_pending(&self) -> bool {
        self.extraction.pending()
    }
}

#[cfg(test)]
#[path = "extraction_tests.rs"]
mod tests;
