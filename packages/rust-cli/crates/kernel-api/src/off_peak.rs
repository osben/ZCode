//! Fork: the desktop Host's off-peak task store as seen from the agent (Node `offpeak-port.ts`;
//! specs/fork-rust-automations.md, slice 3). The OffPeak tools build each request's params; the port sends it for the
//! owner session's workspace and checks the Host's reply against the protocol schema.

use async_trait::async_trait;
use serde_json::Value;

use crate::ids::SessionId;

pub const CREATE: &str = "offPeak/create";
pub const LIST: &str = "offPeak/list";

/// A failed Host request. `code` is the JSON-RPC code the peer reported; `None` when no code applies (the reply failed
/// its schema, the request was refused before it was sent, or the session has no workspace). A business failure of
/// `offPeak/create` is a reply, not an error: the tool classifies it from the reply.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct OffPeakError {
    pub code: Option<i64>,
    pub message: String,
}

impl OffPeakError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }
}

/// The model and ticket of one subagent of an off-peak run (see [`OffPeakPort::child_binding`]). A ticket is always the
/// ticket of `selection`'s run: the two are never chosen separately.
#[derive(Debug, Clone)]
pub struct ChildBinding {
    /// The run the child's work counts for (Node `offPeakExecutionId` on its tasks).
    pub execution: String,
    /// None when the run's input named no model: the child keeps its own.
    pub selection: Option<crate::model::ModelSelection>,
    pub ticket: Option<crate::off_peak_ticket::TicketSource>,
}

/// What a notification turn of top-level session `session` runs on when its notice belongs to an open off-peak run (see
/// [`OffPeakPort::bind_notice_turn`]): the run's model and a ticket for it, chosen together.
#[derive(Debug, Clone)]
pub struct NoticeTurnBinding {
    /// None when the run's input named no model: the turn keeps the session's.
    pub selection: Option<crate::model::ModelSelection>,
    pub ticket: crate::off_peak_ticket::TicketSource,
}

/// What the session title request of an off-peak run's turn is sent with (Node `retainTitleModelContext` with
/// `createBinding`): the run's model and a ticket source that holds a model round of the run until it is dropped.
#[derive(Debug, Clone)]
pub struct TitleBinding {
    /// None when the run's input named no model: the title keeps the session's.
    pub selection: Option<crate::model::ModelSelection>,
    pub ticket: crate::off_peak_ticket::TicketSource,
}

#[async_trait]
pub trait OffPeakPort: Send + Sync {
    /// Fork (slice 3 layer B, Node `prepareOffPeakTurn` with `ownsTurn`): a notification turn `turn` of `session` whose
    /// notices came from work of the run `execution`, after the run's own turn. In one step under the run's lock: when the run
    /// is open and not the user's, the turn becomes the run's turn (it holds a model round of the run, and its end is the
    /// run's main end) and gets the run's model and a ticket; otherwise None and the turn stays ordinary. Called before the
    /// turn's `TurnStarted` event is appended.
    fn bind_notice_turn(
        &self,
        _session: &SessionId,
        _turn: &crate::ids::TurnId,
        _execution: &str,
    ) -> Option<NoticeTurnBinding> {
        None
    }

    /// Fork (slice 3 layer B): the ticket source of the open run `execution`, whichever session asks: the requests of
    /// its turn and of the subagents it started are sent on it. None when no such run is open.
    fn ticket(
        &self,
        _session: &SessionId,
        _execution: &str,
    ) -> Option<crate::off_peak_ticket::TicketSource> {
        None
    }

    /// Fork (Node `retainTitleModelContext`): the binding of the session title that the turn of run `execution` enqueues,
    /// in one step under the run's lock. Some only while that run is open and not the user's: it holds a round of the run
    /// (released when the source is dropped, so the run stays open until the title request ends) and hands out the run's
    /// model and its ticket. None otherwise (no run, another run, an ended or taken over one): the title then goes on the
    /// session's own model and no ticket. Called before the turn's own round is released.
    fn bind_title(&self, _session: &SessionId, _execution: &str) -> Option<TitleBinding> {
        None
    }

    /// Fork (slice 3 layer B, Node `runExploreAgent` with `createChildBinding`): what a subagent of top-level `session` is
    /// started with, read on every start (a resume included) from the session's current open run, in one step: the run's
    /// execution, its model and a ticket for it, or, once the user took the run over, the user's model and no ticket.
    /// None when the session has no open run: the child then runs on the model Node picks without one. The subagent keeps
    /// the binding it got; it never switches to another model later.
    fn child_binding(&self, _session: &SessionId) -> Option<ChildBinding> {
        None
    }

    /// Fork (Node `resolveSubagentSelection` inside an open run): whether a subagent of top-level `session` would be
    /// started on the run's selection (the user's once the run was taken over) instead of its own. Read-only: it
    /// retains no round and sends nothing, unlike [`Self::child_binding`]. True when the session's run is not terminal
    /// and holds that selection; the child's own selection is then never validated. The model the child runs on is
    /// still decided only by `child_binding` at spawn.
    fn overrides_child_selection(&self, _session: &SessionId) -> bool {
        false
    }

    /// Fork: whether the off-peak tools are offered to `session`: its own flag when it was created or resumed with
    /// one, the workspace policy otherwise (Node injects `offPeakPort` into a session's runtime only then, so the model
    /// sees OffPeakCreate and OffPeakList only in such a session).
    fn tools_enabled(&self, _session: &SessionId) -> bool {
        true
    }

    /// Sends `method` with `params` plus the `workspace` ref of `session` (the owner session) and answers the Host's
    /// result once it matched the method's reply schema.
    async fn request(
        &self,
        session: &SessionId,
        method: &str,
        params: Value,
    ) -> Result<Value, OffPeakError>;
}
