//! Fork (slice 3 layer B, specs/fork-rust-automations.md "Background shell commands in the work" and "Notification turns
//! after the run's own turn"): the session side of an off-peak run. A command the run's turn started is the run's work, a
//! notification of the run's work after the run's own turn runs on the run's model and ticket, and a cancel ends all of it.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use rust_cli_kernel_api::agents::{AgentNotice, AgentSignal, AgentSignals, OffPeakAgentWork};
use rust_cli_kernel_api::env::{OperationContext, Origin};
use rust_cli_kernel_api::env_shell::{BackgroundStop, BackgroundTask};
use rust_cli_kernel_api::ids::{AgentId, EnvironmentId, OperationId, ShellTaskId, TurnId};
use rust_cli_kernel_api::machine::Background;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::off_peak::{NoticeTurnBinding, OffPeakError, OffPeakPort};
use rust_cli_kernel_api::off_peak_ticket::{OffPeakTicketSource, Ticket, TicketSource};
use rust_cli_kernel_api::permission::{ExecutionState, PermissionMode};
use rust_cli_kernel_api::session_api::{InputExecution, QueuedKind, SessionHandle};
use rust_cli_kernel_api::testing::{NoticeEnvironment, ScriptedModel, shell_notice, text_response};
use rust_cli_kernel_api::turn_limits::TurnLimits;
use tokio::sync::{Notify, mpsc};

use crate::test_support::{Setup, envelope};

use super::*;

fn run_model() -> ModelSelection {
    let mut model = rust_cli_kernel_api::testing::selection();
    model.model = "run-model".to_owned();
    model
}

/// An input that opens run `execution`: its limits carry the execution and the run's model.
pub(super) fn submit_run(id: &str, execution: &str) -> CommandEnvelope {
    envelope(
        id,
        Command::SubmitWith {
            intent: None,
            kind: QueuedKind::Text,
            text: "run".to_owned(),
            content: Vec::new(),
            delivery: Delivery::Queue,
            execution: Some(InputExecution {
                state: ExecutionState {
                    mode: PermissionMode::Default,
                    plan: false,
                },
                selection: None,
                limits: TurnLimits::default().with_off_peak_run(Some(execution), Some(run_model())),
                keeps_session_state: true,
            }),
            behind_held: false,
            lease: None,
        },
    )
}

/// The scripted model whose first request waits for the gate, so the test can act while the turn runs.
pub(super) struct FirstGated {
    inner: Arc<ScriptedModel>,
    gate: Arc<Notify>,
    first: std::sync::atomic::AtomicBool,
}

impl rust_cli_kernel_api::model::ModelPort for FirstGated {
    fn stream(
        &self,
        request: ModelRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> futures_util::stream::BoxStream<
        'static,
        Result<rust_cli_kernel_api::model::ModelEvent, rust_cli_kernel_api::model::ModelError>,
    > {
        let aborted = cancel.clone();
        let inner = self.inner.stream(request, cancel);
        if !self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return inner;
        }
        let gate = self.gate.clone();
        futures_util::stream::once(async move {
            tokio::select! {
                () = gate.notified() => {}
                () = aborted.cancelled() => {}
            }
        })
        .filter_map(|()| async { None })
        .chain(inner)
        .boxed()
    }
}

pub(super) struct Gated {
    pub(super) model: Arc<ScriptedModel>,
    pub(super) gate: Arc<Notify>,
    pub(super) gated: Arc<FirstGated>,
}

pub(super) fn gated(turns: usize) -> Gated {
    let model = Arc::new(ScriptedModel::new(
        (0..turns).map(|_| text_response(&["done"])).collect(),
    ));
    let gate = Arc::new(Notify::new());
    let gated = Arc::new(FirstGated {
        inner: model.clone(),
        gate: gate.clone(),
        first: std::sync::atomic::AtomicBool::new(true),
    });
    Gated { model, gate, gated }
}

/// Reads events until `count` background notices reached the session (`BackgroundWork` follows the enqueue).
async fn until_background(events: &mut BoxStream<'static, SequencedEvent>, count: usize) {
    let mut seen = 0;
    while seen < count {
        let event = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .unwrap()
            .unwrap();
        if matches!(event.event, KernelEvent::BackgroundWork { .. }) {
            seen += 1;
        }
    }
}

pub(super) async fn until_started(events: &mut BoxStream<'static, SequencedEvent>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .unwrap()
            .unwrap();
        if matches!(event.event, KernelEvent::TurnStarted { .. }) {
            return;
        }
    }
}

fn operation() -> OperationContext {
    OperationContext::new(
        EnvironmentId::new("local"),
        Generation::new("g1"),
        OperationId::new("op_test"),
        Origin::User { session: None },
    )
}

pub(super) async fn is_listed(env: &NoticeEnvironment, task: &str) -> bool {
    env.background_command(BackgroundTask {
        session: SessionId::new("sess_1"),
        task: ShellTaskId::new(task),
        notify_stop: false,
    })
    .await
    .unwrap()
    .is_some()
}

/// A background command the run's turn started is the run's work; one that existed before the turn is not. A stop that
/// sends no notice ends the work.
#[tokio::test]
async fn a_command_started_in_the_runs_turn_is_the_runs_work() {
    let env = Arc::new(NoticeEnvironment::default());
    let id = SessionId::new("sess_1");
    env.run_in(id.clone(), shell_notice(1, "old"));
    let turn = gated(1);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(env.clone()));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    // The turn starts a background command while it runs.
    env.run_in(id.clone(), shell_notice(2, "new"));
    turn.gate.notify_one();
    until_finished(&mut events, 1).await;
    assert_eq!(
        session.off_peak_work("exe_1").await,
        OffPeakAgentWork {
            running: true,
            notifying: false
        }
    );
    assert_eq!(
        session.off_peak_work("exe_2").await,
        OffPeakAgentWork::default(),
        "another run has no such work"
    );
    // A stop sends no notice: the ledger no longer lists the command, and the next read finds no work.
    let stopped = env
        .stop_background_command(
            operation(),
            BackgroundTask {
                session: id,
                task: ShellTaskId::new("new"),
                notify_stop: false,
            },
        )
        .await
        .unwrap();
    assert!(matches!(stopped, BackgroundStop::Stopped { .. }));
    assert_eq!(
        session.off_peak_work("exe_1").await,
        OffPeakAgentWork::default(),
        "the command that existed before the run is never the run's"
    );
}

/// A tagged command that ended and whose notice is not acked yet is a pending notification, not a running command.
#[tokio::test]
async fn an_ended_command_with_its_notice_pending_is_a_pending_notification() {
    let env = Arc::new(NoticeEnvironment::default());
    let turn = gated(2);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(env.clone()));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    // The command started and ended while the turn runs: its notice waits in the lane, not committed or acked.
    env.finish(shell_notice(1, "new"));
    eventually_async(|| async {
        session.off_peak_work("exe_1").await
            == OffPeakAgentWork {
                running: false,
                notifying: true,
            }
    })
    .await;
    turn.gate.notify_one();
    until_finished(&mut events, 2).await;
}

/// The Host cancelled the run: its running commands are stopped without a notice, the ones from before the run stay.
#[tokio::test]
async fn a_cancel_stops_the_runs_commands_and_leaves_the_others() {
    let env = Arc::new(NoticeEnvironment::default());
    let id = SessionId::new("sess_1");
    env.run_in(id.clone(), shell_notice(1, "old"));
    let turn = gated(1);
    let mut setup = Setup::new(turn.gated.clone());
    setup.set_machine(rust_cli_kernel_api::testing::machine(env.clone()));
    let built = setup.build().await;
    let session = &built.session;
    let mut events = session.subscribe(Some(0));
    session.send(submit_run("c1", "exe_1")).await;
    until_started(&mut events).await;
    env.run_in(id, shell_notice(2, "new"));
    turn.gate.notify_one();
    until_finished(&mut events, 1).await;
    session.off_peak_cancel("exe_1").await;
    assert!(
        !is_listed(&env, "new").await,
        "the run's command is stopped"
    );
    assert!(
        is_listed(&env, "old").await,
        "a command of before the run is not"
    );
}

/// The agents' signals of a test, with the acks recorded.
struct Signals {
    receiver: Mutex<Option<mpsc::UnboundedReceiver<AgentSignal>>>,
    acked: Mutex<Vec<u64>>,
}

#[async_trait]
impl AgentSignals for Signals {
    fn signals(&self, _session: &SessionId) -> BoxStream<'static, AgentSignal> {
        let receiver = self.receiver.lock().unwrap().take().unwrap();
        stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|signal| (signal, receiver))
        })
        .boxed()
    }

    async fn ack(&self, _session: &SessionId, seq: u64) {
        self.acked.lock().unwrap().push(seq);
    }

    async fn background(&self, _session: &SessionId) -> Vec<AgentId> {
        Vec::new()
    }
}

fn signals() -> (Arc<Signals>, mpsc::UnboundedSender<AgentSignal>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (
        Arc::new(Signals {
            receiver: Mutex::new(Some(receiver)),
            acked: Mutex::default(),
        }),
        sender,
    )
}

fn notice(seq: u64, execution: Option<&str>) -> AgentSignal {
    AgentSignal::Notice(AgentNotice {
        seq,
        agent: AgentId::new("agent_1"),
        status: rust_cli_kernel_api::env_shell::BackgroundStatus::Completed,
        text: format!("<system-reminder>\nagent {seq} done\n</system-reminder>"),
        off_peak_execution: execution.map(str::to_owned),
    })
}

struct AnyTicket;

#[async_trait]
impl OffPeakTicketSource for AnyTicket {
    async fn acquire(&self) -> Result<Ticket, rust_cli_kernel_api::model::ModelError> {
        Ok(Ticket {
            id: "tkt_1".to_owned(),
            auth: None,
        })
    }

    fn refused_as_expired(
        &self,
        _provider: &str,
        _error: &rust_cli_kernel_api::model::ModelError,
    ) -> bool {
        false
    }

    async fn expired(
        &self,
        _ticket_id: &str,
    ) -> Result<(), rust_cli_kernel_api::model::ModelError> {
        Ok(())
    }
}

/// An off-peak port that binds the notification turns of run `exe_1` and records them.
#[derive(Default)]
struct Port {
    bound: Mutex<Vec<(TurnId, String)>>,
}

#[async_trait]
impl OffPeakPort for Port {
    fn bind_notice_turn(
        &self,
        _session: &SessionId,
        turn: &TurnId,
        execution: &str,
    ) -> Option<NoticeTurnBinding> {
        self.bound
            .lock()
            .unwrap()
            .push((turn.clone(), execution.to_owned()));
        (execution == "exe_1").then(|| NoticeTurnBinding {
            selection: Some(run_model()),
            ticket: TicketSource(Arc::new(AnyTicket)),
        })
    }

    async fn request(
        &self,
        _session: &SessionId,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, OffPeakError> {
        unreachable!("no host request in this test")
    }
}

async fn eventually_async<F, Fut>(mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition did not hold in time");
}

async fn eventually(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition did not hold in time");
}

/// Node `prepareOffPeakTurn`: a notification of the run's work after the run's own turn is the run's turn, on the run's
/// model and ticket. A notification of anything else stays ordinary, on the session's model and with no ticket.
#[tokio::test]
async fn a_notification_turn_of_the_runs_work_runs_on_the_runs_model_and_ticket() {
    let (agents, sender) = signals();
    let port = Arc::new(Port::default());
    let model = Arc::new(ScriptedModel::new(vec![
        text_response(&["one"]),
        text_response(&["two"]),
    ]));
    let mut setup = Setup::new(model.clone());
    setup.agents = agents.clone();
    setup.off_peak = Some(port.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    sender.send(notice(1, Some("exe_1"))).unwrap();
    until_finished(&mut events, 1).await;
    sender.send(notice(2, None)).unwrap();
    until_finished(&mut events, 1).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].selection, run_model());
    assert!(requests[0].options.off_peak_ticket.is_some());
    assert_eq!(
        requests[1].selection,
        rust_cli_kernel_api::testing::selection()
    );
    assert!(requests[1].options.off_peak_ticket.is_none());
    let bound = port.bound.lock().unwrap().clone();
    assert_eq!(bound.len(), 1, "only the stamped notice asks the port");
    assert_eq!(bound[0].1, "exe_1");
    assert_eq!(*agents.acked.lock().unwrap(), [1, 2]);
}

/// Node `dequeueNextBatch`: only notices with the same stamp share a turn.
#[tokio::test]
async fn notices_of_different_runs_do_not_share_a_turn() {
    let (agents, sender) = signals();
    let port = Arc::new(Port::default());
    let turn = gated(4);
    let mut setup = Setup::new(turn.gated.clone());
    setup.agents = agents.clone();
    setup.off_peak = Some(port.clone());
    setup.one_input_per_turn = true;
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built
        .session
        .send(crate::test_support::submit("c1", "go"))
        .await;
    until_started(&mut events).await;
    sender.send(notice(1, Some("exe_1"))).unwrap();
    sender.send(notice(2, None)).unwrap();
    sender.send(notice(3, Some("exe_1"))).unwrap();
    // The three notices are queued behind the running turn once the actor reported each one's work.
    until_background(&mut events, 3).await;
    turn.gate.notify_one();
    until_finished(&mut events, 4).await;
    assert_eq!(
        turn.model.requests().len(),
        4,
        "one turn each, then the input"
    );
    assert_eq!(port.bound.lock().unwrap().len(), 2);
}

/// Node `cancel`: the run's queued notices are dropped and acked, and a notice that arrives after it is dropped too.
#[tokio::test]
async fn a_cancel_drops_and_acks_the_runs_notices() {
    let (agents, sender) = signals();
    let port = Arc::new(Port::default());
    let turn = gated(2);
    let mut setup = Setup::new(turn.gated.clone());
    setup.agents = agents.clone();
    setup.off_peak = Some(port.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built
        .session
        .send(crate::test_support::submit("c1", "go"))
        .await;
    until_started(&mut events).await;
    sender.send(notice(1, Some("exe_1"))).unwrap();
    until_background(&mut events, 1).await;
    built.session.off_peak_cancel("exe_1").await;
    sender.send(notice(2, Some("exe_1"))).unwrap();
    turn.gate.notify_one();
    until_finished(&mut events, 1).await;
    // The ack of notice 2 follows the decision to drop it, so nothing can start a turn after it.
    eventually(|| agents.acked.lock().unwrap().len() == 2).await;
    assert_eq!(
        turn.model.requests().len(),
        1,
        "no notification turn started"
    );
    assert!(port.bound.lock().unwrap().is_empty());
}

/// An off-peak port that binds the title of run `exe_1` and records every ask.
struct TitlePort {
    asked: Mutex<Vec<String>>,
    ticket: TicketSource,
}

impl Default for TitlePort {
    fn default() -> Self {
        Self {
            asked: Mutex::default(),
            ticket: TicketSource(Arc::new(AnyTicket)),
        }
    }
}

#[async_trait]
impl OffPeakPort for TitlePort {
    fn bind_title(
        &self,
        _session: &SessionId,
        execution: &str,
    ) -> Option<rust_cli_kernel_api::off_peak::TitleBinding> {
        self.asked.lock().unwrap().push(execution.to_owned());
        (execution == "exe_1").then(|| rust_cli_kernel_api::off_peak::TitleBinding {
            selection: Some(run_model()),
            ticket: self.ticket.clone(),
        })
    }

    async fn request(
        &self,
        _session: &SessionId,
        _method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, OffPeakError> {
        unreachable!("no host request in this test")
    }
}

const TITLE_INPUT: &str = "Explain the hook trust digest";

fn run_with_title_input(id: &str, execution: &str) -> CommandEnvelope {
    let mut command = submit_run(id, execution);
    if let Command::SubmitWith { text, .. } = &mut command.command {
        *text = TITLE_INPUT.to_owned();
    }
    command
}

fn title_stack(port: Arc<TitlePort>) -> (Setup, Arc<ScriptedModel>) {
    let main = Arc::new(ScriptedModel::new(vec![text_response(&["done"])]));
    let title_model = Arc::new(ScriptedModel::new(vec![text_response(&[
        "{\"title\":\"Hook trust digest\"}",
    ])]));
    let mut setup = Setup::new(main);
    setup.titles = Some(crate::TitleModel {
        model: title_model.clone(),
        directory: None,
        node_prompt: true,
    });
    setup.off_peak = Some(port);
    (setup, title_model)
}

/// Node `retainTitleModelContext`: the title of a turn that belongs to an open run is asked on the run's model and
/// ticket.
#[tokio::test]
async fn a_title_of_a_run_turn_is_bound_to_the_run() {
    let port = Arc::new(TitlePort::default());
    let (setup, title_model) = title_stack(port.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built
        .session
        .send(run_with_title_input("c1", "exe_1"))
        .await;
    until_finished(&mut events, 1).await;
    eventually(|| title_model.requests().len() == 1).await;
    let requests = title_model.requests();
    assert_eq!(requests[0].selection, run_model());
    assert_eq!(
        requests[0].options.off_peak_ticket.as_ref(),
        Some(&port.ticket)
    );
    assert_eq!(*port.asked.lock().unwrap(), ["exe_1"]);
}

/// The existing behaviour of a title outside a run: the session's own model and no ticket, and the port is not asked.
#[tokio::test]
async fn a_title_without_a_run_keeps_the_session_model_and_no_ticket() {
    let port = Arc::new(TitlePort::default());
    let (setup, title_model) = title_stack(port.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built
        .session
        .send(crate::test_support::submit("c1", TITLE_INPUT))
        .await;
    until_finished(&mut events, 1).await;
    eventually(|| title_model.requests().len() == 1).await;
    let requests = title_model.requests();
    assert_eq!(
        requests[0].selection,
        rust_cli_kernel_api::testing::selection()
    );
    assert!(requests[0].options.off_peak_ticket.is_none());
    assert!(port.asked.lock().unwrap().is_empty());
}

/// A run the port does not bind (ended, the user's, another one) leaves the title ordinary.
#[tokio::test]
async fn a_run_the_port_does_not_bind_leaves_the_title_ordinary() {
    let port = Arc::new(TitlePort::default());
    let (setup, title_model) = title_stack(port.clone());
    let built = setup.build().await;
    let mut events = built.session.subscribe(Some(0));
    built
        .session
        .send(run_with_title_input("c1", "exe_2"))
        .await;
    until_finished(&mut events, 1).await;
    eventually(|| title_model.requests().len() == 1).await;
    let requests = title_model.requests();
    assert_eq!(
        requests[0].selection,
        rust_cli_kernel_api::testing::selection()
    );
    assert!(requests[0].options.off_peak_ticket.is_none());
    assert_eq!(*port.asked.lock().unwrap(), ["exe_2"]);
}
