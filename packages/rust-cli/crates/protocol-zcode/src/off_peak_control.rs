//! Fork: the off-peak runs of the agent and `v4/conversation/offPeakControl` (Node `off-peak/runtime.ts`
//! `controlOffPeakRuntime`; specs/fork-rust-automations.md, slice 3).
//!
//! A session holds at most one active run, keyed by its `executionId`. The lifecycle machine owns the run's state;
//! this module routes the Host's `cancel` and `replace_ticket` to it and shapes each effect as a
//! `v4/offPeak/lifecycle` notification with the run's identity (`sessionId`, `executionId`, `offPeakTaskId`). The
//! run's ticket source ([`crate::off_peak_ticket::RunTickets`]) reads the same state to wait for and renew its ticket.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use rust_cli_base::secret::RedactedString;
use rust_cli_kernel_api::agents::OffPeakAgentWork;
use rust_cli_kernel_api::model::ModelError;
use rust_cli_kernel_api::off_peak_ticket::Ticket;
use rust_cli_kernel_api::provider::SuppliedAuth;
use rust_cli_protocol_core::rpc::RpcError;

use serde_json::{Value, json};
use tokio::sync::Notify;

use rust_cli_kernel_api::session_api::TurnOutcome;

use crate::off_peak_lifecycle::{Event, OffPeakLifecycle, Outcome, WorkSnapshot};

/// Node `OFF_PEAK_EXECUTION_TOOL_DENYLIST` aside, a session with an active run refuses a second one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    AlreadyActive,
}

/// Node's ticket-expired business codes (`isOffPeakTicketExpiredCode`): 3102 missed slot, 3106 run timeout.
pub(crate) fn is_expired_code(code: &str) -> bool {
    matches!(code, "3102" | "3106")
}

/// An admitted off-peak input, before its turn opens the run (`modelExecution.offPeak` and the task it creates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRun {
    pub session: String,
    pub execution_id: String,
    pub off_peak_task_id: String,
    pub ticket_id: String,
    pub provider_id: String,
    pub provider_error_code: String,
    /// The model the run's input chose (Node `selection`); subagents of the run are forced onto it.
    pub selection: Option<rust_cli_kernel_api::model::ModelSelection>,
    /// The first ticket's credentials (`modelExecution.requestAuth`, Node `initial.requestAuth`); installed when the turn
    /// opens the run, replaced by a renewal.
    pub request_auth: Option<SuppliedAuth>,
}

/// What [`OffPeakRuns::bind_child`] chose for one subagent.
pub(crate) struct ChildChoice {
    pub session: String,
    pub execution: String,
    pub selection: Option<rust_cli_kernel_api::model::ModelSelection>,
    /// Whether the child gets a ticket (and so holds a round of the run).
    pub ticketed: bool,
}

/// One run of a session.
struct Run {
    session: String,
    execution_id: String,
    off_peak_task_id: String,
    /// The provider the run is bound to and the code that marks its expired ticket (Node `initial.providerErrorCode`).
    provider_id: String,
    provider_error_code: String,
    lifecycle: OffPeakLifecycle,
    /// The credentials the Host sent with the ticket it installed by `replace_ticket` (None for the start ticket).
    request_auth: Option<SuppliedAuth>,
    /// The turns the run owns (Node's `ownsTurn`): the one its input started and the notification turns bound to it. Each end
    /// releases that turn's round. More than one can be listed: the actor binds the next turn right after it appends the
    /// previous turn's end, before the Host's pump has handled that event.
    turns: Vec<String>,
    /// The last read of the run's background agents and of the session's busy answer (`refresh_work`).
    agents: OffPeakAgentWork,
    busy: bool,
    /// The model of the run's own input (None when the input named none).
    selection: Option<rust_cli_kernel_api::model::ModelSelection>,
    /// The model of the user input that took the run over (None until then).
    user_selection: Option<rust_cli_kernel_api::model::ModelSelection>,
}

impl Run {
    /// The facts the lifecycle judges the run by (Node `readWork`): the run's turn or any other work of the session,
    /// the run's background agents, and their notices not yet committed. Queued inputs are in `busy`.
    fn work(&self) -> WorkSnapshot {
        WorkSnapshot {
            main_running: !self.turns.is_empty() || self.busy,
            background_running: self.agents.running,
            pending_notifications: self.agents.notifying,
            pending_inputs: false,
        }
    }
}

/// The answer to one control request: whether the Host's request matched a run, and the notifications it caused.
#[derive(Debug, PartialEq)]
pub struct Control {
    pub accepted: bool,
    pub notifications: Vec<Value>,
}

/// The state a run's ticket source acts on.
pub(crate) enum Poll {
    /// A usable ticket, with the credentials the Host sent for it (None: the ordinary source supplies them).
    Ready(Ticket),
    /// Not usable yet: a renewal is pending or the ticket is not installed.
    Pending,
    /// The run ended; its attempts fail as cancelled (`off_peak_ticket::ended`), not with the run's Node code.
    Ended,
}

/// What an expired ticket does to its run (Node `ticketExpired`).
pub(crate) enum Expiry {
    /// The attempt's ticket was already replaced: retry at once on the current one.
    Immediate,
    /// The renewal was asked for; the notifications it caused, to send to the Host.
    Renewing(Vec<Value>),
    /// The run ended; its attempts fail as cancelled (`off_peak_ticket::ended`), not with the run's Node code.
    Ended,
}

/// One permit: a read of a run's work and its application are one step (`OffPeakRuns::refresh_work`).
struct ReadGate(tokio::sync::Semaphore);

impl Default for ReadGate {
    fn default() -> Self {
        Self(tokio::sync::Semaphore::new(1))
    }
}

/// The runs of this agent, keyed by session id. A finished run stays until a new one replaces it, so a repeated cancel
/// is still answered (Node keeps a terminal controller for idempotent replies).
#[derive(Default)]
pub struct OffPeakRuns {
    runs: Mutex<HashMap<String, Run>>,
    /// Woken on every change of a run, for the attempts waiting for a ticket (Node `waiters`).
    pub(crate) changed: Notify,
    /// Admitted off-peak inputs whose turn has not started, by command id. A run is opened when its turn starts (Node
    /// `prepareOffPeakTurn`), so a refused or dropped input never leaves a run behind.
    pending: Mutex<HashMap<String, PendingRun>>,
    /// The workspace policy (`workspace/updateOffPeakToolPolicy`): the default of a session without a `true` flag.
    policy: AtomicBool,
    /// `offPeakToolEnabled` of the sessions created or resumed with one (Node records it on the session at create).
    session_flags: Mutex<HashMap<String, bool>>,
    /// Held across one read of a run's work and its application (`refresh_work`).
    refresh_gate: ReadGate,
}

impl OffPeakRuns {
    /// Starts a run for `session`. A session with an active run refuses another (Node
    /// `off_peak_execution_already_active`); a finished run is replaced.
    pub fn start(
        &self,
        session: &str,
        execution_id: &str,
        off_peak_task_id: &str,
        ticket_id: &str,
        provider_id: &str,
        provider_error_code: &str,
    ) -> Result<(), StartError> {
        let mut runs = self.lock();
        if let Some(run) = runs.get(session)
            && !run.lifecycle.terminal()
            && run.execution_id != execution_id
        {
            return Err(StartError::AlreadyActive);
        }
        runs.insert(
            session.to_owned(),
            Run {
                session: session.to_owned(),
                execution_id: execution_id.to_owned(),
                off_peak_task_id: off_peak_task_id.to_owned(),
                provider_id: provider_id.to_owned(),
                provider_error_code: provider_error_code.to_owned(),
                lifecycle: OffPeakLifecycle::new(ticket_id),
                request_auth: None,
                turns: Vec::new(),
                agents: OffPeakAgentWork::default(),
                busy: false,
                user_selection: None,
                selection: None,
            },
        );
        // The admitted input keeps the run open until its turn ends (Node: pending inputs count as work).
        if let Some(run) = runs.get_mut(session) {
            run.lifecycle.retain_idle_model_round();
        }
        self.changed.notify_waiters();
        Ok(())
    }

    /// Node `controlOffPeakRuntime`: answers a control request for `session`. A request that matches no run answers
    /// `accepted: false`.
    pub fn control(&self, session: &str, params: &Value) -> Control {
        let mut runs = self.lock();
        let Some(run) = runs.get_mut(session) else {
            return Control {
                accepted: false,
                notifications: Vec::new(),
            };
        };
        if params["sessionId"].as_str() != Some(session)
            || params["executionId"].as_str() != Some(run.execution_id.as_str())
        {
            return Control {
                accepted: false,
                notifications: Vec::new(),
            };
        }
        let control = match params["action"].as_str() {
            Some("cancel") => {
                run.lifecycle.cancel();
                Control {
                    accepted: true,
                    notifications: notifications(run),
                }
            }
            Some("replace_ticket") => {
                let auth = &params["requestAuth"];
                let accepted = match (params["renewalId"].as_u64(), params["ticketId"].as_str()) {
                    (Some(renewal), Some(ticket)) => {
                        // The runtime's facts now (Node `readWork`): the last read of the run's work.
                        let work = run.work();
                        // A repeat of the applied answer is accepted with no effect: only a renewal that installs a
                        // new ticket may install its credentials.
                        let installs = run.lifecycle.ticket_id() != Some(ticket);
                        let accepted = run.lifecycle.replace_ticket(renewal, ticket, work);
                        if accepted && installs {
                            run.request_auth = supplied_auth(auth);
                        }
                        accepted
                    }
                    _ => false,
                };
                Control {
                    accepted,
                    notifications: notifications(run),
                }
            }
            _ => Control {
                accepted: false,
                notifications: Vec::new(),
            },
        };
        self.changed.notify_waiters();
        control
    }

    /// Admits an off-peak input: its run opens when its turn starts. A session with an open run refuses it (Node
    /// `off_peak_execution_already_active`).
    pub fn admit(&self, session: &str, command: &str, run: PendingRun) -> Result<(), StartError> {
        // The runs lock is held across the check and the insert: a run cannot open in between, so an admission that
        // passed the check is never refused later by `start`. Lock order: runs, then pending (never the reverse).
        let runs = self.lock();
        if runs
            .get(session)
            .is_some_and(|open| !open.lifecycle.terminal())
        {
            return Err(StartError::AlreadyActive);
        }
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(command.to_owned(), run);
        drop(runs);
        Ok(())
    }

    /// Withdraws an admitted input the session refused after admission (its draft could not be admitted, or the kernel
    /// refused its submit): no turn starts for it, so its run must not wait for one.
    pub fn discard(&self, session: &str, command: &str) {
        let mut admitted = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if admitted
            .get(command)
            .is_some_and(|pending| pending.session == session)
        {
            admitted.remove(command);
        }
    }

    /// Node `off_peak` session delete: the session's run ends (its attempts end with it), and its flag and admitted inputs
    /// go, so a deleted session leaves no state behind. Returns the run's final notifications, for the Host.
    /// Fork: the session has an off-peak run that has not ended, or an admitted off-peak input whose turn has not
    /// started (Node `getOffPeakExecution(...).lifecycle.terminal === false`, a resident pool protection fact).
    pub(crate) fn has_active_run(&self, session: &str) -> bool {
        let active = self
            .lock()
            .get(session)
            .is_some_and(|run| !run.lifecycle.terminal());
        active
            || self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .any(|pending| pending.session == session)
    }

    pub fn remove_session(&self, session: &str) -> Vec<Value> {
        let notes = match self.lock().remove(session) {
            Some(mut run) => {
                run.lifecycle.cancel();
                notifications(&mut run)
            }
            None => Vec::new(),
        };
        self.session_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session);
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, pending| pending.session != session);
        self.changed.notify_waiters();
        notes
    }

    /// The run `execution` of `session` could not deliver its renewal request (the connection is closed): it ends, so its
    /// attempts end instead of waiting for an answer that cannot come.
    pub(crate) fn abandon_undelivered(&self, session: &str, execution: &str) {
        if let Some(run) = self
            .lock()
            .get_mut(session)
            .filter(|run| run.execution_id == execution)
        {
            run.lifecycle.cancel();
        }
        self.changed.notify_waiters();
    }

    /// The model an admitted off-peak input's run binds to, after its model was edited while queued: its provider and
    /// the model subagents of the run are forced onto.
    pub fn set_pending_selection(
        &self,
        command: &str,
        selection: rust_cli_kernel_api::model::ModelSelection,
    ) {
        if let Some(pending) = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(command)
        {
            pending.provider_id = selection.provider.clone();
            pending.selection = Some(selection);
        }
    }

    /// A turn started with `command`. When the input was admitted as an off-peak run, the run opens now and this turn is
    /// its turn (Node `prepareOffPeakTurn`). Turns of one session run one at a time, so a run from an earlier turn has
    /// ended before this one starts; were it not so, the start is refused and the turn stays ordinary.
    pub fn turn_started(&self, session: &str, turn: &str, command: Option<&str>) {
        let Some(command) = command else {
            return;
        };
        // Only the admission of this session is taken: another session's turn with the same command id leaves it be.
        let pending = {
            let mut admitted = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match admitted.get(command) {
                Some(pending) if pending.session == session => admitted.remove(command),
                _ => None,
            }
        };
        let Some(pending) = pending else {
            return;
        };
        if self
            .start(
                session,
                &pending.execution_id,
                &pending.off_peak_task_id,
                &pending.ticket_id,
                &pending.provider_id,
                &pending.provider_error_code,
            )
            .is_err()
        {
            return;
        }
        if let Some(run) = self.lock().get_mut(session) {
            run.turns.push(turn.to_owned());
            run.selection = pending.selection;
            run.request_auth = pending.request_auth;
        }
        self.changed.notify_waiters();
    }

    /// A turn finished. When it is the run's turn, the run's main side ends with the turn's outcome and the idle round
    /// is released (Node `mainEnded` and the binding's `release`); the run completes once no work is left.
    pub fn turn_finished(&self, session: &str, turn: &str, outcome: &TurnOutcome) -> Vec<Value> {
        let mut runs = self.lock();
        let Some(run) = runs.get_mut(session) else {
            return Vec::new();
        };
        let Some(at) = run.turns.iter().position(|owned| owned == turn) else {
            return Vec::new();
        };
        run.turns.remove(at);
        run.lifecycle.main_ended(lifecycle_outcome(outcome));
        // The turn is still counted as running here: this runs inside the event of its end, before the agents' work
        // and the session's queue are read. The read that follows (`refresh_work`) completes the run or leaves it
        // waiting, as Node's `refreshWork` does after the binding's release.
        run.busy = false;
        let work = WorkSnapshot {
            main_running: true,
            ..WorkSnapshot::default()
        };
        run.lifecycle.release_idle_model_round(work);
        self.changed.notify_waiters();
        notifications(run)
    }

    /// Whether `execution` of `session` is the run and may still use its ticket; otherwise why not.
    pub(crate) fn poll_ticket(&self, session: &str, execution: &str) -> Poll {
        let runs = self.lock();
        let Some(run) = runs
            .get(session)
            .filter(|run| run.execution_id == execution)
        else {
            return Poll::Ended;
        };
        let lifecycle = &run.lifecycle;
        if lifecycle.terminal() {
            return Poll::Ended;
        }
        match lifecycle.ticket_id() {
            Some(id) if lifecycle.ticket_ready() => Poll::Ready(Ticket {
                id: id.to_owned(),
                auth: run.request_auth.clone(),
            }),
            // Node `waitForTicket` rejects a user-owned run's request once no round of the run is open.
            _ if lifecycle.owned_by_user() => Poll::Ended,
            _ => Poll::Pending,
        }
    }

    /// Node `ticketExpired` for the attempt on `ticket`.
    pub(crate) fn expire_ticket(&self, session: &str, execution: &str, ticket: &str) -> Expiry {
        let mut runs = self.lock();
        let Some(run) = runs
            .get_mut(session)
            .filter(|run| run.execution_id == execution)
        else {
            return Expiry::Ended;
        };
        if run.lifecycle.terminal() {
            return Expiry::Ended;
        }
        if run.lifecycle.ticket_id() != Some(ticket) {
            return Expiry::Immediate;
        }
        run.lifecycle.ticket_expired(ticket);
        let notes = notifications(run);
        self.changed.notify_waiters();
        Expiry::Renewing(notes)
    }

    /// Node `retryExpired`: whether `error`, a refusal from `provider`, is the expired-ticket refusal of the run.
    pub(crate) fn refused_as_expired(
        &self,
        session: &str,
        execution: &str,
        provider: &str,
        error: &ModelError,
    ) -> bool {
        let runs = self.lock();
        let Some(run) = runs
            .get(session)
            .filter(|run| run.execution_id == execution)
        else {
            return false;
        };
        let Some(failure) = error.provider() else {
            return false;
        };
        run.provider_id == provider
            && (failure.code == run.provider_error_code || is_expired_code(&failure.code))
    }

    /// Node `refreshWork`: reads the facts the run is judged by and applies them. The agents' work of the run comes
    /// first and the session's busy answer (Node `hasActiveOrQueuedTurnWork`) after it: a notice committed between the
    /// two reads shows up as a running turn, so the run is never seen with neither. One read at a time, so an older
    /// read cannot be applied after a newer one and leave the run waiting for a change that already happened.
    pub(crate) async fn refresh_work(
        &self,
        session: &str,
        handle: &dyn rust_cli_kernel_api::session_api::SessionHandle,
    ) -> Vec<Value> {
        let Ok(_one_at_a_time) = self.refresh_gate.0.acquire().await else {
            return Vec::new();
        };
        let Some(execution) = self.open_execution(session) else {
            return Vec::new();
        };
        let agents = handle.off_peak_work(&execution).await;
        // Unknown must not mean idle: a failed read keeps the run open until the next turn or agent event reads again.
        let busy = handle.busy().await.unwrap_or(true);
        self.apply_work(session, &execution, agents, busy)
    }

    /// Node `lifecycle.workChanged` with the facts of a read. A run that is gone, ended, or another execution's is left
    /// alone. Returns the notifications the change caused.
    pub(crate) fn apply_work(
        &self,
        session: &str,
        execution: &str,
        agents: OffPeakAgentWork,
        busy: bool,
    ) -> Vec<Value> {
        let mut runs = self.lock();
        let Some(run) = runs
            .get_mut(session)
            .filter(|run| run.execution_id == execution)
        else {
            return Vec::new();
        };
        run.agents = agents;
        run.busy = busy;
        let work = run.work();
        run.lifecycle.work_changed(work);
        self.changed.notify_waiters();
        notifications(run)
    }

    /// Node `acceptOffPeakUserTakeover`: a user input applied its own model selection while `session` has an open run.
    /// The run becomes the user's: its notifications are returned, and `selection` is the model its turn moves to at
    /// the next request ([`Self::user_selection`]). A session without an open run, or a run already taken over, is
    /// left alone.
    pub(crate) fn take_over(
        &self,
        session: &str,
        selection: rust_cli_kernel_api::model::ModelSelection,
    ) -> Vec<Value> {
        let mut runs = self.lock();
        let Some(run) = runs
            .get_mut(session)
            .filter(|run| !run.lifecycle.terminal())
        else {
            return Vec::new();
        };
        // The latest accepted selection wins (Node reads the session's current selection every time); the takeover
        // itself, with its notifications, happens once.
        run.user_selection = Some(selection);
        let work = run.work();
        run.lifecycle.take_over(work);
        self.changed.notify_waiters();
        notifications(run)
    }

    /// The model the user took run `execution` over with, once they did (Node `refreshOffPeakTurnAfterTakeover`: the
    /// run's own turn leaves the ticket and the run's model for it).
    pub(crate) fn user_selection(
        &self,
        session: &str,
        execution: &str,
    ) -> Option<rust_cli_kernel_api::model::ModelSelection> {
        self.lock()
            .get(session)
            .filter(|run| run.execution_id == execution && run.lifecycle.owned_by_user())
            .and_then(|run| run.user_selection.clone())
    }

    /// Whether a subagent started now in `session` would run on the run's selection (the user's once the run was taken
    /// over) instead of its own: the run is open and that selection exists (Node `runExploreAgent`:
    /// `!lifecycle.terminal`, then `ownedByUser ? sessionSelection : offPeak.selection`, applied when present). A read
    /// only: unlike [`Self::bind_child`] it holds no round, so asking changes nothing.
    pub(crate) fn overrides_child_selection(&self, session: &str) -> bool {
        self.lock().get(session).is_some_and(|run| {
            !run.lifecycle.terminal()
                && if run.lifecycle.owned_by_user() {
                    run.user_selection.is_some()
                } else {
                    run.selection.is_some()
                }
        })
    }

    /// Node `getOffPeakExecution(this)` with `createChildBinding` and the choice of the child's model, for the session's
    /// current run (a start or a resume alike), in one step under the run's lock, so a takeover
    /// cannot land between the two: a run that is not the user's hands out its model and a ticket (a round is held for
    /// the child's life, [`Self::release_child_round`]); the user's run hands out the user's model and no ticket; an
    /// ended or unknown run binds nothing.
    pub(crate) fn bind_child(&self, session: &str) -> Option<ChildChoice> {
        let mut runs = self.lock();
        let run = runs
            .get_mut(session)
            .filter(|run| !run.lifecycle.terminal())?;
        if run.lifecycle.owned_by_user() {
            return Some(ChildChoice {
                session: run.session.clone(),
                execution: run.execution_id.clone(),
                selection: run.user_selection.clone(),
                ticketed: false,
            });
        }
        if !run.lifecycle.retain_idle_model_round() {
            return None;
        }
        Some(ChildChoice {
            session: run.session.clone(),
            execution: run.execution_id.clone(),
            selection: run.selection.clone(),
            ticketed: true,
        })
    }

    /// Node `retainTitleModelContext`: the title that the turn of `execution` enqueues. An open run of that execution that
    /// is not the user's hands out its model and a ticket, and holds a round for the title request's life
    /// ([`Self::release_child_round`]). Anything else binds nothing: the title is an ordinary request.
    pub(crate) fn bind_title(&self, session: &str, execution: &str) -> Option<ChildChoice> {
        let mut runs = self.lock();
        let run = runs
            .get_mut(session)
            .filter(|run| run.execution_id == execution)?;
        if !run.lifecycle.retain_idle_model_round() {
            return None;
        }
        Some(ChildChoice {
            session: run.session.clone(),
            execution: run.execution_id.clone(),
            selection: run.selection.clone(),
            ticketed: true,
        })
    }

    /// Fork (slice 3 layer B, Node `prepareOffPeakTurn` with `ownsTurn`): notification turn `turn` of `session`, caused by work
    /// of run `execution` after the run's own turn, becomes the run's turn. In one step under the run's lock: an open run
    /// that is not the user's and holds a model round for the turn, records it in `run.turns` (its end is
    /// the run's main end, [`Self::turn_finished`]) and hands out the run's model. Otherwise None: the turn is ordinary.
    pub(crate) fn bind_notice_turn(
        &self,
        session: &str,
        turn: &str,
        execution: &str,
    ) -> Option<Option<rust_cli_kernel_api::model::ModelSelection>> {
        let mut runs = self.lock();
        let run = runs
            .get_mut(session)
            .filter(|run| run.execution_id == execution && !run.lifecycle.terminal())?;
        if run.lifecycle.owned_by_user() || !run.lifecycle.retain_idle_model_round() {
            return None;
        }
        run.turns.push(turn.to_owned());
        let selection = run.selection.clone();
        self.changed.notify_waiters();
        Some(selection)
    }

    /// The child that held a round of run `execution` ended: the round is released, and with it the ticket of a run the
    /// user took over. Returns the notifications that caused.
    pub(crate) fn release_child_round(&self, session: &str, execution: &str) -> Vec<Value> {
        let mut runs = self.lock();
        let Some(run) = runs
            .get_mut(session)
            .filter(|run| run.execution_id == execution)
        else {
            return Vec::new();
        };
        let work = run.work();
        run.lifecycle.release_idle_model_round(work);
        self.changed.notify_waiters();
        notifications(run)
    }

    fn open_execution(&self, session: &str) -> Option<String> {
        self.lock()
            .get(session)
            .filter(|run| !run.lifecycle.terminal())
            .map(|run| run.execution_id.clone())
    }

    /// Whether `session` has a run that has not ended (Node `activeOffPeakTaskId` is set for the run's turns).
    pub(crate) fn has_open_run(&self, session: &str) -> bool {
        self.lock()
            .get(session)
            .is_some_and(|run| !run.lifecycle.terminal())
    }

    /// The session of the open run `execution` that may still hand out a ticket, whichever session asks for it: a run
    /// that ended or that the user took over gives none (Node `createChildBinding`).
    pub(crate) fn open_session(&self, execution: &str) -> Option<String> {
        self.lock()
            .values()
            .find(|run| {
                run.execution_id == execution
                    && !run.lifecycle.terminal()
                    && !run.lifecycle.owned_by_user()
            })
            .map(|run| run.session.clone())
    }

    /// Whether the off-peak tools are offered to `session`: Node gives the runtime its off-peak port when the create or
    /// resume flag is `true` or the workspace policy is on, so a recorded `false` never beats a policy that is on.
    pub fn tools_enabled(&self, session: &str) -> bool {
        let flagged = self
            .session_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session)
            .copied()
            .unwrap_or(false);
        flagged || self.policy.load(Ordering::SeqCst)
    }

    pub fn set_session_enabled(&self, session: &str, enabled: bool) {
        self.session_flags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session.to_owned(), enabled);
    }

    pub fn set_policy(&self, enabled: bool) {
        self.policy.store(enabled, Ordering::SeqCst);
    }

    /// Records the `offPeakToolEnabled` a session's create or resume carried, if any.
    pub fn note_session_flag(&self, session: &str, params: &Value) {
        if let Some(enabled) = params["offPeakToolEnabled"].as_bool() {
            self.set_session_enabled(session, enabled);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Run>> {
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The lifecycle outcome of a turn (Node `OffPeakOutcome`): an interrupted turn is stopped, a failed one failed.
fn lifecycle_outcome(outcome: &TurnOutcome) -> Outcome {
    match outcome {
        TurnOutcome::Interrupted => Outcome::Stopped,
        TurnOutcome::Failed { .. } => Outcome::Failed,
        _ => Outcome::Succeeded,
    }
}

/// The credentials of a `replace_ticket` (Node `ModelRequestAuth`): the key and the headers. None when the answer
/// carries neither, so the ordinary request auth source keeps supplying the credentials (an empty set would suppress it).
/// `accountScope` rides along: the platform refreshes the account's token against it on every attempt. `apiKeyId` is not
/// kept: it only routes the request, and the fork's endpoint edition is direct (it never rewrites an endpoint).
pub(crate) fn supplied_auth(auth: &Value) -> Option<SuppliedAuth> {
    let api_key = auth["apiKey"].as_str().map(RedactedString::new);
    let headers: Vec<(String, RedactedString)> = auth["headers"]
        .as_object()
        .map(|headers| {
            headers
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.clone(), RedactedString::new(value.as_str()?)))
                })
                .collect()
        })
        .unwrap_or_default();
    let account_scope = auth["accountScope"].as_str().map(str::to_owned);
    (api_key.is_some() || !headers.is_empty() || account_scope.is_some()).then_some(SuppliedAuth {
        api_key,
        headers,
        account_scope,
    })
}

fn notifications(run: &mut Run) -> Vec<Value> {
    let events = run.lifecycle.drain_events();
    events.into_iter().map(|event| wire(run, event)).collect()
}

fn wire(run: &Run, event: Event) -> Value {
    let identity = json!({
        "sessionId": run.session,
        "executionId": run.execution_id,
        "offPeakTaskId": run.off_peak_task_id,
    });
    let mut out = identity.as_object().cloned().unwrap_or_default();
    let body = match event {
        Event::StateChanged(state) => json!({"type": "state_changed", "state": state.wire()}),
        Event::TicketNeeded {
            renewal_id,
            expired_ticket_id,
        } => {
            json!({"type": "ticket_needed", "renewalId": renewal_id, "expiredTicketId": expired_ticket_id})
        }
        Event::TicketReleased { ticket_id } => {
            json!({"type": "ticket_released", "ticketId": ticket_id})
        }
        Event::UserTakeover => json!({"type": "user_takeover"}),
        Event::Completed { outcome } => json!({"type": "completed", "outcome": outcome.wire()}),
    };
    if let Some(fields) = body.as_object() {
        out.extend(fields.clone());
    }
    Value::Object(out)
}

/// The notification a run's lifecycle effect is sent as (Node `v4/offPeak/lifecycle`).
pub(crate) const LIFECYCLE: &str = "v4/offPeak/lifecycle";

/// The off-peak state of sessions that were permanently removed: each run ends, and the Host is told its final state
/// (every deletion path calls this: session delete, tree erase, and the deletion execution).
pub(crate) async fn forget_sessions(context: &crate::context::Context, sessions: &[&str]) {
    for session in sessions {
        for notification in context.off_peak.remove_session(session) {
            context.peer.notify(LIFECYCLE, &notification).await;
        }
    }
}

/// `v4/conversation/offPeakControl` (Host to agent): the params were checked by the inbound schema. The answer says
/// whether a run matched, and each effect of the request is sent as a `v4/offPeak/lifecycle` notification.
pub(crate) async fn control_request(
    context: &crate::context::Context,
    params: &Value,
) -> Result<Value, RpcError> {
    let session = params["sessionId"].as_str().unwrap_or_default();
    let control = context.off_peak.control(session, params);
    for notification in &control.notifications {
        context.peer.notify(LIFECYCLE, notification).await;
    }
    Ok(json!({"accepted": control.accepted}))
}

#[cfg(test)]
#[path = "off_peak_control_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "off_peak_notice_turn_tests.rs"]
mod notice_turn_tests;
