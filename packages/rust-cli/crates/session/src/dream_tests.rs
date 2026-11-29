//! Fork (project memory, slice 5): the actor's side of the manual `/dream` (specs/fork-rust-project-memory.md section 6.5). The memory
//! agent is a double that decides the admission and ends the run when the test says so, so the order of events is the test's.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::dream::{
    DreamAdmission, DreamLease, DreamOutcome, DreamSkip, DreamSlot, DreamStatus,
};
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::memory_agent::{
    DreamJob, DreamProgress, ExtractionJob, ExtractionOutcome, ProjectMemoryAgents, ReadStateCopy,
    UsageSink,
};
use rust_cli_kernel_api::message::{ContentBlock, Message};
use rust_cli_kernel_api::session_api::{Ack, Command, EndReason, KernelEvent, SessionHandle};
use rust_cli_kernel_api::testing::{ScriptedModel, text_response};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::test_support::{Built, Setup, envelope, finished, submit, until};

/// A run the double received: the test ends it with `end`.
struct Started {
    job: DreamJob,
    slot_root: String,
    cancel: CancellationToken,
    progress: Arc<dyn DreamProgress>,
    end: oneshot::Sender<DreamOutcome>,
}

struct Agents {
    admissions: Mutex<VecDeque<DreamAdmission>>,
    /// The `running_here` of each admission asked.
    asked: Mutex<Vec<bool>>,
    runs: mpsc::UnboundedSender<Started>,
    abandoned: Mutex<usize>,
    /// When set, an admission announces itself on `.0` and waits for a permit on `.1` before it answers.
    hold: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

impl Agents {
    fn new(runs: mpsc::UnboundedSender<Started>) -> Self {
        Self {
            admissions: Mutex::default(),
            asked: Mutex::default(),
            runs,
            abandoned: Mutex::default(),
            hold: None,
        }
    }

    fn will(&self, admission: DreamAdmission) {
        self.admissions.lock().unwrap().push_back(admission);
    }
}

fn slot() -> DreamSlot {
    DreamSlot {
        root: ROOT.to_owned(),
        lease: DreamLease {
            token: "token".to_owned(),
            prior: None,
        },
        sessions: vec!["sess_2".to_owned()],
        guard: rust_cli_kernel_api::dream::SlotGuard::default(),
    }
}

#[async_trait]
impl ProjectMemoryAgents for Agents {
    async fn root(&self, _session: &SessionId) -> Option<String> {
        // No extraction after the notification turn: the gate of the extraction is closed.
        None
    }

    fn copy_read_state(&self, session: &SessionId) -> ReadStateCopy {
        ReadStateCopy::shared(session)
    }

    async fn extract(
        &self,
        _job: ExtractionJob,
        _usage: Arc<dyn UsageSink>,
        _cancel: CancellationToken,
    ) -> ExtractionOutcome {
        ExtractionOutcome::Success
    }

    async fn dream_admit(&self, _session: &SessionId, running_here: bool) -> DreamAdmission {
        self.asked.lock().unwrap().push(running_here);
        if let Some((entered, release)) = &self.hold {
            entered.notify_one();
            release.notified().await;
        }
        self.admissions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| DreamAdmission::Admitted(Box::new(slot())))
    }

    async fn dream_abandon(&self, _slot: DreamSlot) {
        *self.abandoned.lock().unwrap() += 1;
    }

    async fn dream_run(
        &self,
        job: DreamJob,
        slot: DreamSlot,
        progress: Arc<dyn DreamProgress>,
        _usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> DreamOutcome {
        let (end, ended) = oneshot::channel();
        let started = Started {
            job,
            slot_root: slot.root,
            cancel,
            progress,
            end,
        };
        if self.runs.send(started).is_err() {
            return DreamOutcome::Failed {
                message: "no test".to_owned(),
            };
        }
        // A close cancels the token and the double still waits for the test: the session must wait for it too.
        ended.await.unwrap_or(DreamOutcome::Failed {
            message: "ended".to_owned(),
        })
    }
}

const ROOT: &str = "/data/memories/projects/p-1/memory";

async fn built(replies: usize) -> (Built, Arc<Agents>, mpsc::UnboundedReceiver<Started>) {
    let model = Arc::new(ScriptedModel::new(
        (0..replies)
            .map(|n| text_response(&[&format!("reply {n}")]))
            .collect(),
    ));
    let (runs, started) = mpsc::unbounded_channel();
    let agents = Arc::new(Agents::new(runs));
    let mut setup = Setup::new(model);
    setup.memory_agents = Some(agents.clone());
    (setup.build().await, agents, started)
}

async fn next(started: &mut mpsc::UnboundedReceiver<Started>) -> Started {
    tokio::time::timeout(std::time::Duration::from_secs(5), started.recv())
        .await
        .expect("a run within five seconds")
        .expect("the double is alive")
}

fn is_work(event: &KernelEvent) -> bool {
    matches!(event, KernelEvent::DreamWork { .. })
}

fn work_of(events: &[KernelEvent]) -> Vec<rust_cli_kernel_api::dream::DreamWork> {
    events
        .iter()
        .filter_map(|event| match event {
            KernelEvent::DreamWork { work } => Some(work.clone()),
            _ => None,
        })
        .collect()
}

/// The display-only replies among the events.
fn replies_of(events: &[KernelEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            KernelEvent::DisplayReply { message, .. } => Some(text_of(message)),
            _ => None,
        })
        .collect()
}

fn text_of(message: &Message) -> String {
    let content = match message {
        Message::User(user) => &user.content,
        Message::Assistant(assistant) => &assistant.content,
        _ => return String::new(),
    };
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_dream_turn_replies_then_registers_and_starts_the_run() {
    let (built, agents, mut started) = built(1).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    let seen = until(&mut events, is_work).await;
    // The turn ended first (the run starts when it completed), and the entry is the one Node's Started event makes.
    assert!(seen.iter().any(finished), "{seen:?}");
    let work = work_of(&seen).remove(0);
    assert_eq!(work.status, DreamStatus::Running);
    assert!(work.cancellable);
    assert!(work.id.starts_with("dream-"));
    assert_eq!(work.title, rust_cli_memory::DREAM_TASK_DESCRIPTION);
    assert_eq!(work.ended_at_ms, None);
    let run = next(&mut started).await;
    assert_eq!(run.slot_root, ROOT);
    // Main's history before the command: the command is not part of what the dream reads.
    assert!(run.job.history.is_empty());
    assert!(!run.cancel.is_cancelled());
    // Node keeps the command and its reply out of the conversation: nothing is committed, and the reply is a display-only row
    // of the turn (review round 1, item 3).
    let view = built.session.view().await.unwrap();
    assert!(
        view.messages.is_empty(),
        "the dream command left messages in the conversation: {:?}",
        view.messages
    );
    assert_eq!(
        replies_of(&seen),
        vec![rust_cli_memory::started_reply().to_owned()]
    );
    assert_eq!(*agents.asked.lock().unwrap(), vec![false]);
    run.end
        .send(DreamOutcome::Failed {
            message: "x".to_owned(),
        })
        .unwrap();
}

/// Node never puts the command or its reply into `messageHistory`, so the next main request carries neither (review round 1, item 3).
#[tokio::test]
async fn the_next_main_request_carries_neither_the_command_nor_its_reply() {
    let model = Arc::new(ScriptedModel::new(vec![text_response(&["hello"])]));
    let (runs, mut started) = mpsc::unbounded_channel();
    let agents = Arc::new(Agents::new(runs));
    let mut setup = Setup::new(model.clone());
    setup.memory_agents = Some(agents);
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    until(&mut events, is_work).await;
    let run = next(&mut started).await;
    built.session.send(submit("c2", "what is up")).await;
    until(&mut events, finished).await;
    let requests = format!("{:?}", model.requests());
    assert!(requests.contains("what is up"), "{requests}");
    assert!(!requests.contains("<command-name>/dream"), "{requests}");
    assert!(
        !requests.contains(rust_cli_memory::started_reply()),
        "{requests}"
    );
    run.end
        .send(DreamOutcome::Failed {
            message: "x".to_owned(),
        })
        .unwrap();
}

/// Review round 1 (item 6): a session on an ACP agent's model refuses `/dream` with Node's external-agent words, before the port is
/// asked anything and whether or not memory is on (`turn.ts`: the refusal comes before the `/dream` branch).
#[tokio::test]
async fn an_acp_session_refuses_dream_with_the_external_agent_words() {
    let (built, agents, mut started) = built(0).await;
    let mut events = built.session.subscribe(None);
    built
        .session
        .send(envelope(
            "c_model",
            Command::SetModel {
                selection: rust_cli_kernel_api::model::ModelSelection::new(
                    "acp:codex".to_owned(),
                    "default".to_owned(),
                ),
            },
        ))
        .await;
    for (id, text) in [("c1", "/dream"), ("c2", "/dream now")] {
        built.session.send(submit(id, text)).await;
        let seen = until(&mut events, finished).await;
        let failure = seen.iter().find_map(|event| match event {
            KernelEvent::TurnFinished {
                outcome: rust_cli_kernel_api::session_api::TurnOutcome::Failed { message, .. },
                ..
            } => Some(message.clone()),
            _ => None,
        });
        assert_eq!(
            failure.as_deref(),
            Some(
                "ACP agent codex runs only interactive chat turns; /dream need a ZCode model. Switch the model to continue."
            ),
            "{text}: {seen:?}"
        );
        assert!(replies_of(&seen).is_empty());
    }
    assert!(agents.asked.lock().unwrap().is_empty());
    assert!(started.try_recv().is_err());
    assert!(built.session.view().await.unwrap().messages.is_empty());
}

/// Review round 2: Node checks the turn's abort after the launch (`dream.ts:82`). An interrupt that lands while the admission is
/// still running ends the turn as interrupted, starts no run and gives the slot back.
#[tokio::test]
async fn an_interrupt_during_admission_starts_no_run_and_gives_the_slot_back() {
    let model = Arc::new(ScriptedModel::new(Vec::new()));
    let (runs, mut started) = mpsc::unbounded_channel();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let mut agents = Agents::new(runs);
    agents.hold = Some((entered.clone(), release.clone()));
    let agents = Arc::new(agents);
    let mut setup = Setup::new(model);
    setup.memory_agents = Some(agents.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    entered.notified().await;
    built.session.send(envelope("c2", Command::Interrupt)).await;
    // The interrupt is in before the admission answers.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    release.notify_one();
    let seen = until(&mut events, finished).await;
    assert!(
        seen.iter().any(|event| matches!(
            event,
            KernelEvent::TurnFinished {
                outcome: rust_cli_kernel_api::session_api::TurnOutcome::Interrupted,
                ..
            }
        )),
        "{seen:?}"
    );
    assert!(replies_of(&seen).is_empty());
    assert!(work_of(&seen).is_empty());
    assert_eq!(*agents.abandoned.lock().unwrap(), 1);
    assert!(started.try_recv().is_err());
}

#[tokio::test]
async fn progress_labels_title_the_entry_and_the_end_publishes_the_result() {
    let (built, _agents, mut started) = built(1).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    until(&mut events, is_work).await;
    let run = next(&mut started).await;
    run.progress.activity("Model request 1\u{2026}".to_owned());
    run.progress.activity("Model request 1\u{2026}".to_owned());
    run.progress.activity("Write /m/a.md".to_owned());
    let seen = until(
        &mut events,
        |event| matches!(event, KernelEvent::DreamWork { work } if work.title == "Write /m/a.md"),
    )
    .await;
    // The same label twice is one update.
    let labels: Vec<String> = work_of(&seen).into_iter().map(|work| work.title).collect();
    assert_eq!(labels, ["Model request 1\u{2026}", "Write /m/a.md"]);
    run.end
        .send(DreamOutcome::Consolidated {
            summary: "Dream summary\nsecond".to_owned(),
            touched_paths: vec!["/m/a.md".to_owned()],
        })
        .unwrap();
    let seen = until(&mut events, |event| {
        matches!(event, KernelEvent::DreamWork { work } if work.status == DreamStatus::Completed)
    })
    .await;
    let done = work_of(&seen).pop().unwrap();
    assert_eq!(done.title, "Dream summary");
    assert!(!done.cancellable);
    assert!(done.ended_at_ms.is_some());
    // The completion notice opens a model turn that carries the summary and the files.
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    let notice = view
        .messages
        .iter()
        .map(text_of)
        .find(|text| text.starts_with("Background memory consolidation (dream) finished."))
        .expect("the notice is in the conversation");
    assert!(notice.contains("Dream summary\nsecond"));
    assert!(notice.contains("Files changed: /m/a.md"));
}

#[tokio::test]
async fn a_stop_from_the_panel_cancels_the_run_and_opens_no_turn() {
    let (built, _agents, mut started) = built(1).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    let seen = until(&mut events, is_work).await;
    let id = work_of(&seen).remove(0).id;
    let run = next(&mut started).await;
    let ack = built
        .session
        .send(envelope("c2", Command::StopTask { task: id.clone() }))
        .await;
    assert!(matches!(ack, Ack::Accepted { .. }), "{ack:?}");
    // The abort is requested and the entry stops offering a cancel; the run's own end publishes the terminal entry.
    until(&mut events, |event| {
        matches!(event, KernelEvent::DreamWork { work } if !work.cancellable && work.status == DreamStatus::Running)
    })
    .await;
    assert!(run.cancel.is_cancelled());
    run.end
        .send(DreamOutcome::Failed {
            message: "the dream was cancelled".to_owned(),
        })
        .unwrap();
    let seen = until(&mut events, |event| {
        matches!(event, KernelEvent::DreamWork { work } if work.status == DreamStatus::Cancelled)
    })
    .await;
    assert_eq!(work_of(&seen).pop().unwrap().title, "Dream cancelled");
    // A second stop of a run that ended is refused like any unknown task.
    let ack = built
        .session
        .send(envelope("c3", Command::StopTask { task: id }))
        .await;
    assert!(matches!(ack, Ack::Rejected { .. }), "{ack:?}");
    // No notification turn: only the command's own turn ever finished.
    let view = built.session.view().await.unwrap();
    assert!(
        !view
            .messages
            .iter()
            .any(|message| text_of(message).starts_with("Background memory consolidation"))
    );
}

#[tokio::test]
async fn a_failed_run_is_published_and_notified() {
    let (built, _agents, mut started) = built(1).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    until(&mut events, is_work).await;
    next(&mut started)
        .await
        .end
        .send(DreamOutcome::Failed {
            message: "boom".to_owned(),
        })
        .unwrap();
    let seen = until(&mut events, |event| {
        matches!(event, KernelEvent::DreamWork { work } if work.status == DreamStatus::Failed)
    })
    .await;
    assert_eq!(work_of(&seen).pop().unwrap().title, "Dream failed");
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    assert!(
        view.messages
            .iter()
            .map(text_of)
            .any(|text| text == "Background memory consolidation (dream) failed: boom.")
    );
}

#[tokio::test]
async fn a_skipped_launch_replies_with_the_skip_sentence_and_starts_nothing() {
    let (built, agents, mut started) = built(0).await;
    agents.will(DreamAdmission::Skipped(DreamSkip::NoFreshTranscripts));
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    let seen = until(&mut events, finished).await;
    assert_eq!(
        replies_of(&seen),
        vec![rust_cli_memory::skip_reply(DreamSkip::NoFreshTranscripts).to_owned()]
    );
    assert!(built.session.view().await.unwrap().messages.is_empty());
    assert!(started.try_recv().is_err());
    assert_eq!(*agents.abandoned.lock().unwrap(), 0);
}

#[tokio::test]
async fn arguments_are_a_usage_reply_and_dreamer_is_not_the_command() {
    let (built, agents, mut started) = built(1).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream now")).await;
    let seen = until(&mut events, finished).await;
    assert_eq!(
        replies_of(&seen),
        vec![rust_cli_memory::usage_reply().to_owned()]
    );
    // The port is not asked for a usage error.
    assert!(agents.asked.lock().unwrap().is_empty());
    // `/dreamer` is an ordinary input: the model answers it.
    built.session.send(submit("c2", "/dreamer")).await;
    until(&mut events, finished).await;
    let view = built.session.view().await.unwrap();
    assert_eq!(text_of(view.messages.last().unwrap()), "reply 0");
    assert!(agents.asked.lock().unwrap().is_empty());
    assert!(started.try_recv().is_err());
}

#[tokio::test]
async fn a_second_dream_while_one_runs_is_told_the_session_has_a_run() {
    let (built, agents, mut started) = built(1).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    until(&mut events, is_work).await;
    let run = next(&mut started).await;
    agents.will(DreamAdmission::Skipped(DreamSkip::LockHeld));
    built.session.send(submit("c2", "/dream")).await;
    let seen = until(&mut events, finished).await;
    // The first admission asked with no run, the second with one of this session.
    assert_eq!(*agents.asked.lock().unwrap(), vec![false, true]);
    assert_eq!(
        replies_of(&seen),
        vec![rust_cli_memory::skip_reply(DreamSkip::LockHeld).to_owned()]
    );
    run.end
        .send(DreamOutcome::Failed {
            message: "x".to_owned(),
        })
        .unwrap();
}

#[tokio::test]
async fn a_failed_launch_fails_the_command_turn() {
    let (built, agents, mut started) = built(0).await;
    agents.will(DreamAdmission::Failed(
        "the lock could not be read".to_owned(),
    ));
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    let seen = until(&mut events, finished).await;
    assert!(
        seen.iter()
            .any(|event| matches!(event, KernelEvent::TurnFinished { outcome, .. } if !matches!(outcome, rust_cli_kernel_api::session_api::TurnOutcome::Success))),
        "{seen:?}"
    );
    assert!(started.try_recv().is_err());
}

#[tokio::test]
async fn a_close_cancels_the_run_and_waits_for_it() {
    let (built, _agents, mut started) = built(0).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    until(&mut events, is_work).await;
    let run = next(&mut started).await;
    let close = async { built.session.close(EndReason::PromptInputExit).await };
    tokio::pin!(close);
    tokio::select! {
        () = run.cancel.cancelled() => {}
        _ = &mut close => panic!("the close ended before the run was cancelled"),
    }
    // The double has not ended: the close keeps waiting for it.
    let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut close).await;
    assert!(early.is_err(), "the close ended with the run still going");
    run.end
        .send(DreamOutcome::Failed {
            message: "cancelled".to_owned(),
        })
        .unwrap();
    close.await;
}

/// Node `drainBackgroundDreams(60_000)`: a run that does not settle is not waited for after a minute.
#[tokio::test(start_paused = true)]
async fn a_close_stops_waiting_for_a_run_that_does_not_settle_after_sixty_seconds() {
    let (built, _agents, mut started) = built(0).await;
    let mut events = built.session.subscribe(None);
    built.session.send(submit("c1", "/dream")).await;
    until(&mut events, is_work).await;
    let run = next(&mut started).await;
    let begun = tokio::time::Instant::now();
    built.session.close(EndReason::PromptInputExit).await;
    assert!(run.cancel.is_cancelled());
    assert!(begun.elapsed() >= std::time::Duration::from_secs(60));
    // Node only stops waiting and lets the promise run on: the run's task is not aborted, so its end can still be delivered and its
    // own cleanup (the lock marker) still runs.
    assert!(
        run.end
            .send(DreamOutcome::Failed {
                message: "late".to_owned(),
            })
            .is_ok(),
        "the close aborted the run instead of leaving it to settle"
    );
}
