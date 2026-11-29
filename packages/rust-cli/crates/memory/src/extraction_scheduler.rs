//! Fork (slice 4): Node's extraction scheduler (`core/src/memory/extraction.ts` `createMemoryExtractionScheduler`) as a plain state
//! machine. One session owns one of these (the session actor); it never runs anything itself. `schedule` and `finished` say which
//! snapshot to run next, the owner starts it in a detached task and reports its end with `finished`, so the order of events is
//! the order of calls and no timer decides anything.

use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::Message;
use tokio_util::sync::CancellationToken;

use crate::extraction_gate::{Decision, PathScope, evaluate};

/// What the owner captured at the moment a successful turn ended. `payload` is whatever the owner needs to run it (the model,
/// the view of the session, the tool snapshot).
pub struct Snapshot<P> {
    /// The last message of the turn; the cursor moves here.
    pub boundary: MessageId,
    pub messages: Vec<Message>,
    pub root: String,
    pub working_directory: String,
    pub payload: P,
}

/// How an execution ended (Node `MemoryExtractionExecutionStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Success,
    NoOp,
    Error,
    Aborted,
}

/// A snapshot that passed the gate and is to run now.
pub struct Run<P> {
    pub snapshot: Snapshot<P>,
    /// The `~N messages` of the prompt.
    pub message_count: usize,
    /// Cancelled by `shutdown`.
    pub cancel: CancellationToken,
}

pub struct Scheduler<P> {
    cursor: Option<MessageId>,
    running: Option<MessageId>,
    pending: Option<Snapshot<P>>,
    shutting_down: bool,
    cancel: CancellationToken,
}

impl<P> Default for Scheduler<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> Scheduler<P> {
    pub fn new() -> Self {
        Self {
            cursor: None,
            running: None,
            pending: None,
            shutting_down: false,
            cancel: CancellationToken::new(),
        }
    }

    pub fn cursor(&self) -> Option<&MessageId> {
        self.cursor.as_ref()
    }

    /// An execution is running or a snapshot waits.
    pub fn has_pending_work(&self) -> bool {
        self.running.is_some() || self.pending.is_some()
    }

    /// A turn ended. With an execution running the snapshot replaces the waiting one (only the latest is kept); otherwise it is
    /// judged now.
    pub fn schedule(&mut self, snapshot: Snapshot<P>) -> Option<Run<P>> {
        if self.shutting_down {
            return None;
        }
        self.pending = Some(snapshot);
        if self.running.is_some() {
            return None;
        }
        self.pump()
    }

    /// The running execution ended. The cursor moves to its boundary on success and no-op, not on error or abort, and not
    /// after `shutdown`; then the waiting snapshot, if any, is judged.
    pub fn finished(&mut self, status: Status) -> Option<Run<P>> {
        let boundary = self.running.take()?;
        if !self.shutting_down && matches!(status, Status::Success | Status::NoOp) {
            self.cursor = Some(boundary);
        }
        if self.shutting_down {
            self.pending = None;
            return None;
        }
        self.pump()
    }

    /// The session closes: the running execution is cancelled, the waiting snapshot dropped, later schedules refused.
    pub fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.pending = None;
        self.cancel.cancel();
    }

    /// Judges the waiting snapshot against the cursor of this moment. A skip moves the cursor to its boundary and the snapshot
    /// that arrived meanwhile is judged next; there is none while this runs, so the loop ends at the first run or the first
    /// empty slot.
    fn pump(&mut self) -> Option<Run<P>> {
        while let Some(snapshot) = self.pending.take() {
            let scope = PathScope {
                root: &snapshot.root,
                working_directory: &snapshot.working_directory,
            };
            match evaluate(&snapshot.messages, self.cursor.as_ref(), &scope) {
                Decision::Skip { .. } => {
                    self.cursor = Some(snapshot.boundary);
                }
                Decision::Run { message_count } => {
                    self.running = Some(snapshot.boundary.clone());
                    return Some(Run {
                        snapshot,
                        message_count,
                        cancel: self.cancel.clone(),
                    });
                }
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "extraction_scheduler_tests.rs"]
mod tests;
