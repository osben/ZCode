//! Fork (desktop App): the types of the manual `/dream` (specs/fork-rust-project-memory.md, slice 5).
//!
//! The session actor owns the run table and the turn; the runtime's host runs the consolidation. These are the values that cross
//! that boundary ([`crate::memory_agent::ProjectMemoryAgents`]), the `backgroundWorks` entry the actor publishes
//! ([`DreamWork`], carried by [`crate::session_api_events::KernelEvent::DreamWork`]), the one-shot reminder table
//! ([`MemoryUpdates`]) and the row the store gives the session filter ([`DreamSource`]).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::ids::SessionId;

/// Why a launch did not start a run (Node `ProjectMemoryDreamSkipReason`, without the automatic timing the product never calls).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DreamSkip {
    /// No memory root: the gate is closed. Logged only, no journal row (there is no directory to hold one).
    Disabled,
    /// A remote workspace. Logged only. Rust's app-server holds local primary environments only, so nothing reaches it.
    Remote,
    /// A run of this session, or a live marker, holds the lock.
    LockHeld,
    /// No model-io transcript newer than the last consolidation.
    NoFreshTranscripts,
}

/// The marker a lease replaced, as Node's `StoredMarker` keeps it for the restore.
#[derive(Clone, Debug, PartialEq)]
pub struct PriorMarker {
    /// The file's modification time in milliseconds, with the fraction the file system has.
    pub mtime_ms: f64,
    /// The token the prior marker carried, if it had one.
    pub token: Option<String>,
}

/// The ownership of the lock marker for one run (Node `DreamLockLease`): a unique token and the marker it replaced.
#[derive(Clone, Debug, PartialEq)]
pub struct DreamLease {
    pub token: String,
    pub prior: Option<PriorMarker>,
}

/// What a launch decided.
#[derive(Debug)]
pub enum DreamAdmission {
    Skipped(DreamSkip),
    Admitted(Box<DreamSlot>),
    /// The launch itself failed (the store or the lock could not be read). Node throws, and the command turn fails with it.
    Failed(String),
}

/// What the admitter keeps to give the lock marker back when a slot is dropped without being run or abandoned (a run task the scope
/// refused or dropped before its first poll, a hand-off that never arrived).
pub trait SlotCleanup: Send + Sync {
    /// The slot ended its own way (the run settled the marker, or the slot was abandoned): do nothing on drop.
    fn disarm(&mut self);
}

/// The cleanup owner of a slot. Dropping it armed runs the cleanup.
#[derive(Default)]
pub struct SlotGuard(Option<Box<dyn SlotCleanup>>);

impl SlotGuard {
    pub fn new(cleanup: impl SlotCleanup + 'static) -> Self {
        Self(Some(Box::new(cleanup)))
    }

    pub fn disarm(&mut self) {
        if let Some(mut cleanup) = self.0.take() {
            cleanup.disarm();
        }
    }
}

impl std::fmt::Debug for SlotGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SlotGuard")
            .field("armed", &self.0.is_some())
            .finish()
    }
}

/// An admitted launch: the lock is held, the journal has not started. The session either runs it or gives it back
/// ([`crate::memory_agent::ProjectMemoryAgents::dream_abandon`]).
#[derive(Debug)]
pub struct DreamSlot {
    /// The session's project memory root.
    pub root: String,
    pub lease: DreamLease,
    /// The sessions whose transcripts are newer than the last consolidation (Node `transcriptSessionIds`).
    pub sessions: Vec<String>,
    /// Gives the marker back when the slot is dropped unused.
    pub guard: SlotGuard,
}

/// How a consolidation ended. The session decides cancelled from its own token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DreamOutcome {
    Consolidated {
        summary: String,
        touched_paths: Vec<String>,
    },
    /// The text is the error's message (empty when there was none).
    Failed { message: String },
}

/// The one-shot reminder a finished dream leaves for the session's next request (Node `ProjectMemoryUpdate`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryUpdate {
    pub paths: Vec<String>,
    pub in_context_paths: Vec<String>,
    pub summary: String,
}

/// The pending reminder of each session: set by the run, taken once by the next main request's context step. A newer update
/// replaces an older one that was not taken, as Node's single field does.
#[derive(Default)]
pub struct MemoryUpdates {
    pending: Mutex<HashMap<SessionId, MemoryUpdate>>,
    /// The update each session's last take gave, until it is given back or taken over by the next take.
    in_flight: Mutex<HashMap<SessionId, MemoryUpdate>>,
}

impl MemoryUpdates {
    pub fn set(&self, session: &SessionId, update: MemoryUpdate) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.clone(), update);
    }

    /// Takes the session's pending update. A copy stays as the one in flight until [`Self::give_back`] or the next take, so a
    /// request that cannot store it can return it (Node keeps `pendingMemoryUpdate` in a local for the catch).
    pub fn take(&self, session: &SessionId) -> Option<MemoryUpdate> {
        let update = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
        let mut flying = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &update {
            Some(update) => {
                flying.insert(session.clone(), update.clone());
            }
            None => {
                flying.remove(session);
            }
        }
        update
    }

    /// The update the last [`Self::take`] gave for the session could not be stored: put it back unless a newer one arrived
    /// meanwhile (Node `??=`).
    pub fn give_back(&self, session: &SessionId) {
        let update = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
        if let Some(update) = update {
            self.restore(session, update);
        }
    }

    /// Puts an update back after its write failed, unless a newer one arrived meanwhile (Node `??=`).
    pub fn restore(&self, session: &SessionId, update: MemoryUpdate) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(session.clone())
            .or_insert(update);
    }

    /// The session closed.
    pub fn forget(&self, session: &SessionId) {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }
}

/// The status of a dream work, before the wire mapping (`completed` waits as `resultPending`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DreamStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// A dream as the session's `backgroundWorks` shows it (Node's `BackgroundTaskStarted/Updated/Completed` with
/// `taskKind: "dream"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamWork {
    /// `dream-<uuid>`.
    pub id: String,
    pub title: String,
    pub status: DreamStatus,
    pub cancellable: bool,
    /// When the run was registered (epoch milliseconds).
    pub started_at_ms: u64,
    /// When it ended; None while it runs.
    pub ended_at_ms: Option<u64>,
}

/// One row of the shared session index, as the dream's session filter reads it (Node `SessionInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DreamSource {
    pub id: SessionId,
    /// `session.task_type`; None is a NULL column, which counts as a main session.
    pub task_type: Option<String>,
    /// The row's `workspace_id` when it is not empty.
    pub workspace_id: Option<String>,
    pub directory: String,
    /// The stored incognito profile; None for a normal session.
    pub incognito: Option<crate::incognito::IncognitoProfile>,
}

#[cfg(test)]
#[path = "dream_tests.rs"]
mod tests;
