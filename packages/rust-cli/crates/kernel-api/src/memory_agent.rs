//! Fork (desktop App): the port between a session and the project memory agent that runs after its turns
//! (specs/fork-rust-project-memory.md, slice 4).
//!
//! The session actor owns the per-session state (what runs, what waits, the cursor), takes the snapshot when a turn succeeds and
//! starts the run in a detached task. The runtime implements this port: it builds the requests as Main does, runs the tools of the
//! memory agent and records the usage of every request. Only the desktop app-server installs one.

use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::ids::{RunId, SessionId};
use crate::message::Message;
use crate::metering::ModelCall;
use crate::model::ModelSelection;
use crate::session_ops::RunView;

/// What the session took when the turn ended, and what its gate decided.
#[derive(Clone, Debug)]
pub struct ExtractionJob {
    pub session: SessionId,
    /// The run of the turn that ended (the request headers and the agent catalog's once-per-run read use it).
    pub run: RunId,
    /// The memory root of the session (`<cli>/memories/projects/<key>/memory`).
    pub root: String,
    /// Main's history up to the turn's last message.
    pub history: Vec<Message>,
    /// The state Main's requests used: the model the turn ran on, the workspace, the mode and the plan flags.
    pub view: RunView,
    pub selection: ModelSelection,
    /// The `~N messages` of the prompt.
    pub message_count: usize,
    /// Main's shell directory when the extraction was scheduled (Node `runtime.workingDirectory`): the policy and the tools both
    /// resolve relative paths against it, whatever Main's shell does afterwards.
    pub working_directory: String,
    /// The run's own copy of Main's read state, taken when the extraction was scheduled.
    pub read_state: Arc<ReadStateCopy>,
}

type Release = Box<dyn Fn(&SessionId) + Send + Sync>;

/// A copy of a session's read state under a key of its own. Dropping the last handle frees it, so a snapshot that is replaced or
/// dropped while it waits leaves nothing behind.
pub struct ReadStateCopy {
    key: SessionId,
    release: Option<Release>,
}

impl ReadStateCopy {
    pub fn new(key: SessionId, release: impl Fn(&SessionId) + Send + Sync + 'static) -> Self {
        Self {
            key,
            release: Some(Box::new(release)),
        }
    }

    /// No copy: the run shares the session's own table (a double of the port that has no read state).
    pub fn shared(session: &SessionId) -> Self {
        Self {
            key: session.clone(),
            release: None,
        }
    }

    pub fn key(&self) -> &SessionId {
        &self.key
    }
}

impl Drop for ReadStateCopy {
    fn drop(&mut self) {
        if let Some(release) = &self.release {
            release(&self.key);
        }
    }
}

impl std::fmt::Debug for ReadStateCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadStateCopy")
            .field("key", &self.key)
            .finish()
    }
}

/// How a run ended. The session moves its cursor on `Success` only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractionOutcome {
    Success,
    Error,
    Aborted,
}

/// Where the usage row of each request of the run goes: the session records it, attributed to itself (Node
/// `recordProjectMemoryAgentModelUsageFact`).
#[async_trait]
pub trait UsageSink: Send + Sync {
    async fn record(&self, call: ModelCall);
}

#[async_trait]
pub trait ProjectMemoryAgents: Send + Sync {
    /// The project memory root of the session when its gate is open now (Host switch, features, incognito, main-equivalent,
    /// local primary): None means the session gets no extraction.
    async fn root(&self, session: &SessionId) -> Option<String>;

    /// Copies the session's read state now, when the extraction is scheduled (Node `new Map(runtime.readFileState)`). Nothing the
    /// run does to the copy reaches the session, and what the session does afterwards does not reach the copy.
    fn copy_read_state(&self, session: &SessionId) -> ReadStateCopy {
        ReadStateCopy::shared(session)
    }

    /// Runs one extraction to its end. `cancel` is the session's close: once it is cancelled no further request is sent and no tool
    /// runs.
    async fn extract(
        &self,
        job: ExtractionJob,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> ExtractionOutcome;
}
