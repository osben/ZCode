//! Fork (desktop App): the manual `/dream` in the session actor (specs/fork-rust-project-memory.md, slice 5; Node
//! `core/src/runtime/methods/dream.ts` and `launchManualProjectMemoryDream`).
//!
//! The actor owns the run table (at most one run per session, as Node's `backgroundDreamRuns.size > 0` check), the cancel and the
//! close. The command is its own turn: the input, then the reply as an assistant message. The turn's task asks the port to admit the
//! launch (gate, sessions with fresh transcripts, lock marker), hands the admitted slot to the actor through a [`Handoff`], and ends
//! at once. When the turn completes the actor registers the run, publishes its `backgroundWorks` entry and starts the detached task;
//! when the turn does not complete the slot is given back. The run's end publishes the final entry and, unless the user cancelled it,
//! queues the completion notice that opens a model turn.
//!
//! ```text
//! /dream turn task                actor                                         run task
//!   agents.dream_admit ---------->
//!   Launch into Handoff
//!   commit input + reply, end ---> finish_turn: take Handoff
//!                                    turn completed: launch_dream -------------> agents.dream_run (<= 50 requests)
//!                                    else: agents.dream_abandon                   progress labels --> actor (title)
//!   stop (panel) ---------------> stop_task: token.cancel, entry not cancellable
//!                                  <---------------------------------------------- DreamOutcome
//!                                  entry completed | failed | cancelled
//!                                  notice (not when cancelled) -> a model turn
//!   close ----------------------> token.cancel, wait <= 60 s, then release
//! ```

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rust_cli_kernel_api::clock::Ids;
use rust_cli_kernel_api::dream::{
    DreamAdmission, DreamOutcome, DreamSkip, DreamSlot, DreamStatus, DreamWork,
};
use rust_cli_kernel_api::ids::{MessageId, RunId, SessionId};
use rust_cli_kernel_api::memory_agent::{DreamJob, DreamProgress, ProjectMemoryAgents, UsageSink};
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, Message, StopReason, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::session_api::{Ack, CommandResult, KernelEvent};
use rust_cli_kernel_api::user_command;
use rust_cli_memory::{
    DREAM_TASK_DESCRIPTION, DreamCommand, completed_description, notification_text,
    notification_title, skip_reply, started_reply, usage_reply,
};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::actor::Actor;
use crate::lane::Waiting;
use crate::slash::Inputs;

/// Node `drainBackgroundDreams(60_000)`: how long a close waits for the cancelled run to settle.
const DRAIN_MS: u64 = 60_000;
/// Node `DREAM_COMMAND_USAGE_RESPONSE`'s command word.
const NAME: &str = "dream";

/// The input is `/dream` (or `/dream` and arguments): the command's parse, on the typed text.
pub(crate) fn command(text: &str) -> Option<DreamCommand> {
    rust_cli_memory::parse_dream_command(text)
}

/// What an admitted launch carries to the actor: the slot, and Main's state as the command found it.
pub(crate) struct Launch {
    slot: DreamSlot,
    history: Vec<Message>,
    selection: ModelSelection,
    run: RunId,
}

/// The place the turn's task puts its [`Launch`] for the actor to take when the turn ends.
#[derive(Default)]
pub(crate) struct Handoff(Mutex<Option<Launch>>);

impl Handoff {
    fn put(&self, launch: Launch) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(launch);
    }

    fn take(&self) -> Option<Launch> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The turn's inputs for `/dream`: the admission, and the reply text it decides. `agents` is None for a session that offers no
/// dream (an external agent's model, or a build without the memory agent): the answer is the disabled one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn inputs(
    agents: Option<Arc<dyn ProjectMemoryAgents>>,
    command: DreamCommand,
    session: &SessionId,
    running_here: bool,
    prompt: MessageId,
    ids: &dyn Ids,
    (history, selection, run): (Vec<Message>, ModelSelection, RunId),
    handoff: &Handoff,
) -> Result<Inputs, String> {
    let text = match command {
        DreamCommand::Usage => usage_reply(),
        DreamCommand::Run => match agents {
            None => skip_reply(DreamSkip::Disabled),
            Some(agents) => match agents.dream_admit(session, running_here).await {
                DreamAdmission::Skipped(reason) => skip_reply(reason),
                DreamAdmission::Failed(message) => return Err(message),
                DreamAdmission::Admitted(slot) => {
                    handoff.put(Launch {
                        slot: *slot,
                        history,
                        selection,
                        run,
                    });
                    started_reply()
                }
            },
        },
    };
    let input = Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: prompt,
        content: vec![ContentBlock::Text {
            text: user_command::command_input(NAME, ""),
        }],
        origin: UserOrigin::Human,
    });
    // Node streams the text with a non-main source and keeps it out of the model's history. Rust has no display-only assistant
    // row, so the text is an assistant message of the turn (specs/fork-rust-project-memory.md 6.5, known difference 1).
    let reply = Message::Assistant(AssistantMessage {
        id: ids.message(),
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        model: NAME.to_owned(),
        stop_reason: Some(StopReason::EndTurn),
        usage: None,
    });
    Ok(Inputs {
        messages: vec![input, reply],
        query: false,
        plain: false,
    })
}

/// A label from the run, in the actor's loop.
struct ChannelProgress(mpsc::UnboundedSender<String>);

impl DreamProgress for ChannelProgress {
    fn activity(&self, label: String) {
        let _ = self.0.send(label);
    }
}

struct Run {
    token: CancellationToken,
    task: rust_cli_base::Task<DreamOutcome>,
    work: DreamWork,
}

/// The per-session state.
pub(crate) struct Dreams {
    /// The turn that is the `/dream` command: set when it starts, taken when it ends.
    pub(crate) handoff: Option<Arc<Handoff>>,
    run: Option<Run>,
    progress: mpsc::UnboundedReceiver<String>,
    progress_tx: mpsc::UnboundedSender<String>,
    /// When a close stops waiting for the run (epoch milliseconds).
    drain_until: Option<u64>,
}

impl Default for Dreams {
    fn default() -> Self {
        let (progress_tx, progress) = mpsc::unbounded_channel();
        Self {
            handoff: None,
            run: None,
            progress,
            progress_tx,
            drain_until: None,
        }
    }
}

impl Dreams {
    /// A run is going: the session is not released before it has ended (or the close stopped waiting for it).
    pub(crate) fn pending(&self) -> bool {
        self.run.is_some()
    }
}

/// What the loop's dream arm woke for.
pub(crate) enum Event {
    Done(Result<DreamOutcome, rust_cli_base::TaskError>),
    Progress(String),
    Expired,
}

/// The next thing the run does; pending while there is no run.
pub(crate) async fn next(dreams: &mut Dreams, now_ms: u64) -> Event {
    let Dreams {
        run,
        progress,
        drain_until,
        ..
    } = dreams;
    let Some(run) = run.as_mut() else {
        return std::future::pending().await;
    };
    tokio::select! {
        done = &mut run.task => Event::Done(done),
        Some(label) = progress.recv() => Event::Progress(label),
        () = until(*drain_until, now_ms) => Event::Expired,
    }
}

async fn until(deadline: Option<u64>, now_ms: u64) {
    match deadline {
        Some(at) => tokio::time::sleep(Duration::from_millis(at.saturating_sub(now_ms))).await,
        None => std::future::pending().await,
    }
}

impl Actor {
    /// The `/dream` turn ended. A completed turn registers and starts the admitted run; any other end gives the slot back.
    pub(crate) async fn finish_dream_turn(&mut self, handoff: Arc<Handoff>, completed: bool) {
        let Some(launch) = handoff.take() else {
            return;
        };
        let Some(agents) = self.deps.memory_agents.clone() else {
            return;
        };
        if !completed || self.closing.is_some() || self.shutting_down {
            agents.dream_abandon(launch.slot).await;
            return;
        }
        self.launch_dream(agents, launch).await;
    }

    async fn launch_dream(&mut self, agents: Arc<dyn ProjectMemoryAgents>, launch: Launch) {
        let Launch {
            slot,
            history,
            selection,
            run,
        } = launch;
        let id = format!("dream-{}", self.deps.ids.execution());
        let token = CancellationToken::new();
        let (progress_tx, progress) = mpsc::unbounded_channel();
        self.dreams.progress = progress;
        self.dreams.progress_tx = progress_tx.clone();
        let working_directory = rust_cli_kernel_api::env_shell::current_dir(
            self.deps.machines.primary_machine().shell().as_ref(),
            &self.meta.workspace,
            &self.meta.id,
        )
        .await
        .as_str()
        .to_owned();
        let job = DreamJob {
            session: self.meta.id.clone(),
            run,
            history,
            view: self.run_view(),
            selection,
            working_directory,
            read_state: Arc::new(agents.copy_read_state(&self.meta.id)),
        };
        let usage: Arc<dyn UsageSink> = Arc::new(crate::extraction::ActorUsage::new(&self.asks));
        let cancel = token.clone();
        let task = self.deps.spawner.spawn("dream-run", async move {
            agents
                .dream_run(
                    job,
                    slot,
                    Arc::new(ChannelProgress(progress_tx)),
                    usage,
                    cancel,
                )
                .await
        });
        let work = DreamWork {
            id,
            title: DREAM_TASK_DESCRIPTION.to_owned(),
            status: DreamStatus::Running,
            cancellable: true,
            started_at_ms: self.deps.clock.now_ms(),
            ended_at_ms: None,
        };
        self.log
            .append(KernelEvent::DreamWork { work: work.clone() });
        self.dreams.run = Some(Run { token, task, work });
    }

    /// A progress label from the run: the entry's title, unless the run ended, was cancelled or says the same again.
    pub(crate) fn on_dream_progress(&mut self, label: String) {
        let Some(run) = &mut self.dreams.run else {
            return;
        };
        if run.token.is_cancelled() || run.work.title == label {
            return;
        }
        run.work.title = label;
        let work = run.work.clone();
        self.log.append(KernelEvent::DreamWork { work });
    }

    /// The run ended (or its task did not): the final entry, then the notice that opens a model turn, except for a cancel.
    pub(crate) async fn on_dream_done(
        &mut self,
        done: Result<DreamOutcome, rust_cli_base::TaskError>,
    ) {
        let Some(mut run) = self.dreams.run.take() else {
            return;
        };
        self.dreams.drain_until = None;
        let cancelled = run.token.is_cancelled();
        let outcome = done.unwrap_or_else(|error| DreamOutcome::Failed {
            message: error.to_string(),
        });
        let (status, title) = match &outcome {
            DreamOutcome::Consolidated { summary, .. } => {
                (DreamStatus::Completed, completed_description(summary))
            }
            DreamOutcome::Failed { .. } if cancelled => {
                (DreamStatus::Cancelled, "Dream cancelled".to_owned())
            }
            DreamOutcome::Failed { .. } => (DreamStatus::Failed, "Dream failed".to_owned()),
        };
        run.work.status = status;
        run.work.title = title;
        run.work.cancellable = false;
        run.work.ended_at_ms = Some(self.deps.clock.now_ms());
        self.log.append(KernelEvent::DreamWork {
            work: run.work.clone(),
        });
        // A user-initiated cancel needs no turn: they already saw the stop land. A close drops the notice as Node's
        // shutdown does.
        if status == DreamStatus::Cancelled || self.closing.is_some() || self.shutting_down {
            return;
        }
        self.inbox.push_notice(Waiting::DreamNotice {
            text: notification_text(&outcome),
            origin: json!({
                "backgroundSource": "dream",
                "title": notification_title(&outcome),
                "workId": run.work.id,
            }),
        });
        if self.running.is_none() {
            self.start_next().await;
        }
    }

    /// The close waited long enough: the run is not waited for any more (Node `drainBackgroundDreams` timing out).
    pub(crate) fn on_dream_expired(&mut self) {
        tracing::warn!(
            event = "memory.dream.drain_timeout",
            "the dream did not settle before the close gave up waiting"
        );
        if let Some(run) = self.dreams.run.take() {
            run.task.abort();
        }
        self.dreams.drain_until = None;
    }

    /// A close or a process shutdown: the run is cancelled and waited for, for at most a minute.
    pub(crate) fn shutdown_dreams(&mut self) {
        if let Some(run) = &self.dreams.run {
            run.token.cancel();
            self.dreams.drain_until = Some(self.deps.clock.now_ms() + DRAIN_MS);
        }
    }

    /// The panel's stop of a dream (Node `stopLocalDreamBackgroundTask`): the abort is requested and the entry stops offering a
    /// cancel; the run's own end publishes the terminal entry.
    pub(crate) fn stop_dream(&mut self, task: &str) -> Option<Ack> {
        let run = self.dreams.run.as_mut().filter(|run| run.work.id == task)?;
        if !run.token.is_cancelled() {
            run.token.cancel();
            run.work.cancellable = false;
            let work = run.work.clone();
            self.log.append(KernelEvent::DreamWork { work });
        }
        Some(Ack::Accepted {
            result: CommandResult::Stopped {
                message: format!("Stopped dream {task}"),
            },
        })
    }
}

#[cfg(test)]
#[path = "dream_tests.rs"]
mod tests;
