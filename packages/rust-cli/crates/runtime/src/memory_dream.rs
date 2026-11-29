//! Fork (specs/fork-rust-project-memory.md, slice 5): the runtime side of the manual `/dream`, Node's
//! `core/src/runtime/helpers/project-memory-dream.ts`.
//!
//! `admit_dream` is the launch gate in Node's order (root, a run of this session, the sessions whose model-io transcripts are newer
//! than the last consolidation, the lock marker), each skip with its journal row. `run_dream` is the consolidation: the memory agent
//! loop of slice 4 with the dream prompt and 50 requests, a snapshot of every file a call is about to touch, one usage row per
//! request, then the commit in Node's order: journal finalized, the pending `memory_update` set and the read state of the touched
//! files dropped, the lock marker stamped `succeeded`. Any other end finalizes the journal as failed and restores the marker.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use rust_cli_kernel_api::clock::{Clock, Ids};
use rust_cli_kernel_api::dream::{
    DreamAdmission, DreamOutcome, DreamSkip, DreamSlot, MemoryUpdate, MemoryUpdates,
};
use rust_cli_kernel_api::env::EnvPath;
use rust_cli_kernel_api::ids::{MachineName, MessageId, SessionId};
use rust_cli_kernel_api::incognito::IncognitoKey;
use rust_cli_kernel_api::memory_agent::{DreamJob, DreamProgress, UsageSink};
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::model::{ModelError, ModelRequest, QuerySource};
use rust_cli_kernel_api::orchestration::IsolatedFiles;
use rust_cli_kernel_api::provider::auxiliary_selection;
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::store::StoreQueries;
use rust_cli_memory::{
    AgentCall, AgentHost, Ending, Executed, IdSource, JournalHandle, JournalStatus, JournalTrigger,
    Reply, acquire_dream_lock, activity_label, begin_journal, build_dream_prompt,
    final_assistant_text, last_consolidated_at, load_memory_overrides, record_journal_skip,
    request_label, restore_after_failure, run_agent_loop_in_place, select_dream_sessions,
    update_summary, write_consolidated_at,
};
use rust_cli_policy::memory_agent::{AgentScope, dream_touched_paths};
use rust_cli_tools::file_state::FileKey;
use tokio_util::sync::CancellationToken;

use crate::memory_agent::{EXCLUDED_TOOL, MemoryAgentGate, MemoryAgents, RunHost, Unhooked};

/// Node `DREAM_MAX_TURNS`.
const MAX_REQUESTS: usize = 50;
const SOURCE: SideSource = SideSource::ProjectMemoryDream;

/// What the dream needs beyond the extraction's parts.
pub(crate) struct DreamSupport {
    /// The shared session index: the rows the session filter reads, and a session's listed workspace.
    pub(crate) store: Arc<dyn StoreQueries>,
    /// The directory the model-io files are written to (`model-io-<session>.jsonl`), which the prompt names as the transcript root.
    pub(crate) model_io_dir: PathBuf,
    pub(crate) updates: Arc<MemoryUpdates>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) ids: Arc<dyn Ids>,
}

/// The kernel's `Ids` as the memory crate's id source.
struct IdsSource(Arc<dyn Ids>);

impl IdSource for IdsSource {
    fn next_id(&self) -> String {
        self.0.execution()
    }
}

/// The cleanup owner of the lock lease from admission on, held by the slot. Node's promise keeps running after the close stops
/// waiting for it, so its `finally` restores the marker; a Rust task can be aborted or never polled, which drops the slot with no
/// failure path run. Dropped armed, this restores the marker on the runtime. Every normal end has settled the marker already
/// (stamped it, or restored it) and disarms.
struct RestoreOnDrop {
    armed: Option<(PathBuf, rust_cli_kernel_api::dream::DreamLease)>,
}

impl RestoreOnDrop {
    fn arm(root: &Path, lease: &rust_cli_kernel_api::dream::DreamLease) -> Self {
        Self {
            armed: Some((root.to_path_buf(), lease.clone())),
        }
    }
}

impl rust_cli_kernel_api::dream::SlotCleanup for RestoreOnDrop {
    fn disarm(&mut self) {
        self.armed = None;
    }
}

impl Drop for RestoreOnDrop {
    fn drop(&mut self) {
        let Some((root, lease)) = self.armed.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = restore_after_failure(&root, &lease).await {
                tracing::warn!(
                    event = "memory.dream.failed",
                    error = %error,
                    "the dream lock could not be restored after the slot was dropped"
                );
            }
        });
    }
}

/// Why a consolidation did not finish, and in which phase (Node `DreamFailurePhase`).
struct Failure {
    commit: bool,
    message: String,
}

impl Failure {
    fn run(message: impl Into<String>) -> Self {
        Self {
            commit: false,
            message: message.into(),
        }
    }
}

fn millis(time: std::time::SystemTime) -> f64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

impl DreamSupport {
    /// Node `recordDreamSkip`: the log line, then the journal row; a journal failure is logged and never changes the skip.
    async fn skip(&self, root: &Path, reason_code: &str) {
        tracing::info!(
            event = "memory.dream.run.skipped",
            reason_code,
            trigger = "manual",
            "a dream was skipped"
        );
        let now = i64::try_from(self.clock.now_ms()).unwrap_or(i64::MAX);
        if let Err(error) = record_journal_skip(
            root,
            JournalTrigger::Manual,
            reason_code,
            now,
            &IdsSource(self.ids.clone()),
        )
        .await
        {
            tracing::warn!(
                event = "memory.dream.journal.failed",
                operation = "skip",
                error = %error,
                "the dream journal could not be written"
            );
        }
    }
}

impl MemoryAgents {
    /// Node `launchManualProjectMemoryDream` up to the registration of the run.
    pub(crate) async fn admit_dream(
        &self,
        session: &SessionId,
        running_here: bool,
    ) -> DreamAdmission {
        let Some(dream) = &self.dream else {
            return DreamAdmission::Skipped(DreamSkip::Disabled);
        };
        // No memory root exists to hold a journal row, so this skip is logged only. (A remote workspace has no root either.)
        let Some(root) = self.roots.root(session).await else {
            tracing::info!(
                event = "memory.dream.run.skipped",
                reason_code = "disabled",
                trigger = "manual",
                "a dream was skipped"
            );
            return DreamAdmission::Skipped(DreamSkip::Disabled);
        };
        let root = PathBuf::from(root);
        if running_here {
            dream.skip(&root, "lock_held").await;
            return DreamAdmission::Skipped(DreamSkip::LockHeld);
        }
        match self.admit_slot(dream, session, &root).await {
            Ok(Err(skip)) => DreamAdmission::Skipped(skip),
            Ok(Ok(slot)) => DreamAdmission::Admitted(Box::new(slot)),
            Err(message) => DreamAdmission::Failed(message),
        }
    }

    /// Node `acquireDreamRunSlot` for the manual mode: the sessions with fresh transcripts, then the lock.
    async fn admit_slot(
        &self,
        dream: &DreamSupport,
        session: &SessionId,
        root: &Path,
    ) -> Result<Result<DreamSlot, DreamSkip>, String> {
        let now_ms = dream.clock.now_ms();
        let last = last_consolidated_at(root)
            .await
            .map_err(|error| error.to_string())?;
        let workspace = dream
            .store
            .session_workspace(session)
            .await
            .map_err(|error| error.to_string())?;
        let Some(workspace) = workspace else {
            return Ok(Err(DreamSkip::Disabled));
        };
        let rows = dream
            .store
            .dream_sources()
            .await
            .map_err(|error| error.to_string())?;
        let selected = select_dream_sessions(
            session,
            &workspace.directory,
            workspace.identity.as_deref(),
            &rows,
        );
        // The gate reads the transcript's own mtime: the session row's update time does not say whether the transcript changed
        // since the last consolidation.
        let mut fresh = Vec::new();
        for id in selected {
            let file = dream.model_io_dir.join(format!("model-io-{id}.jsonl"));
            if let Ok(Some(modified)) = rust_cli_fs::regular_file_modified(&file).await
                && millis(modified) > last
            {
                fresh.push(id.as_str().to_owned());
            }
        }
        // The manual minimum is one session.
        if fresh.is_empty() {
            dream.skip(root, "no_new_turns").await;
            return Ok(Err(DreamSkip::NoFreshTranscripts));
        }
        let ids = IdsSource(dream.ids.clone());
        let lease = acquire_dream_lock(root, now_ms as f64, std::process::id(), &ids)
            .await
            .map_err(|error| error.to_string())?;
        let Some(lease) = lease else {
            dream.skip(root, "lock_held").await;
            return Ok(Err(DreamSkip::LockHeld));
        };
        Ok(Ok(DreamSlot {
            root: root.to_string_lossy().into_owned(),
            guard: rust_cli_kernel_api::dream::SlotGuard::new(RestoreOnDrop::arm(root, &lease)),
            lease,
            sessions: fresh,
        }))
    }

    /// Node `restoreDreamSlot`: a slot that will not run gives the marker back.
    pub(crate) async fn abandon_dream(&self, mut slot: DreamSlot) {
        slot.guard.disarm();
        if let Err(error) = restore_after_failure(Path::new(&slot.root), &slot.lease).await {
            tracing::warn!(
                event = "memory.dream.failed",
                error = %error,
                "the dream lock could not be restored"
            );
        }
    }

    /// Node `runDreamConsolidation`: the run, then the commit or the failure path. A run that is dropped before it ends (its task
    /// aborted by a scope close) leaves the marker to [`RestoreOnDrop`].
    pub(crate) async fn run_dream(
        &self,
        job: DreamJob,
        slot: DreamSlot,
        progress: Arc<dyn DreamProgress>,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> DreamOutcome {
        let mut slot = slot;
        let mut guard = std::mem::take(&mut slot.guard);
        let outcome = self
            .run_dream_held(job, slot, progress, usage, cancel)
            .await;
        guard.disarm();
        outcome
    }

    async fn run_dream_held(
        &self,
        job: DreamJob,
        slot: DreamSlot,
        progress: Arc<dyn DreamProgress>,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> DreamOutcome {
        let Some(dream) = &self.dream else {
            self.abandon_dream(slot).await;
            return DreamOutcome::Failed {
                message: "dream is not available".to_owned(),
            };
        };
        let root = PathBuf::from(&slot.root);
        let ids: Arc<dyn IdSource> = Arc::new(IdsSource(dream.ids.clone()));
        let started = dream.clock.now_ms();
        // The lock is already held here, so the journal run starts only after the single-writer gate.
        let journal = match begin_journal(
            &root,
            JournalTrigger::Manual,
            i64::try_from(started).unwrap_or(i64::MAX),
            ids,
        )
        .await
        {
            Ok(handle) => Some(handle),
            Err(error) => {
                journal_failed("begin", &error);
                None
            }
        };
        tracing::info!(
            event = "memory.dream.run.started",
            session_count = slot.sessions.len(),
            trigger = "manual",
            "a dream run started"
        );
        let result = self
            .consolidate(
                dream,
                &job,
                &slot,
                journal.as_ref(),
                progress,
                usage,
                &cancel,
            )
            .await;
        match result {
            Ok(done) => {
                tracing::info!(
                    event = "memory.dream.run.completed",
                    duration_ms = dream.clock.now_ms().saturating_sub(started),
                    "a dream run completed"
                );
                DreamOutcome::Consolidated {
                    summary: done.0,
                    touched_paths: done.1,
                }
            }
            Err(failure) => {
                tracing::warn!(
                    event = "memory.dream.failed",
                    error = %failure.message,
                    "the dream consolidation failed"
                );
                let reason = if cancel.is_cancelled() {
                    "aborted"
                } else if failure.commit {
                    "commit_failed"
                } else {
                    "error"
                };
                self.finalize(dream, journal.as_ref(), JournalStatus::Failed, Some(reason))
                    .await;
                self.abandon_dream(slot).await;
                DreamOutcome::Failed {
                    message: failure.message,
                }
            }
        }
    }

    /// Node `finalizeDreamJournalSafely`: a journal failure is logged and never fails the run.
    async fn finalize(
        &self,
        dream: &DreamSupport,
        journal: Option<&JournalHandle>,
        status: JournalStatus,
        reason: Option<&str>,
    ) {
        let Some(journal) = journal else {
            return;
        };
        let now = i64::try_from(dream.clock.now_ms()).unwrap_or(i64::MAX);
        if let Err(error) = journal.finalize(status, reason, now).await {
            journal_failed("finalize", &error);
        }
    }

    /// The prompt, the loop and the commit. `Ok` holds the summary and the touched paths.
    #[allow(clippy::too_many_arguments)]
    async fn consolidate(
        &self,
        dream: &DreamSupport,
        job: &DreamJob,
        slot: &DreamSlot,
        journal: Option<&JournalHandle>,
        progress: Arc<dyn DreamProgress>,
        usage: Arc<dyn UsageSink>,
        cancel: &CancellationToken,
    ) -> Result<(String, Vec<String>), Failure> {
        let root = slot.root.clone();
        let working_directory = job.working_directory.clone();
        // An incognito profile without `systemPromptOverrides` ignores the override files (Node drops them from the config).
        let overrides_allowed = !self
            .incognito
            .excludes(&job.session, IncognitoKey::SystemPromptOverrides);
        let override_body = match (&self.home, overrides_allowed) {
            (Some(home), true) => load_memory_overrides(home).await.dream,
            _ => None,
        };
        let prompt = build_dream_prompt(
            &root,
            override_body.as_deref(),
            &slot.sessions,
            &dream.model_io_dir.to_string_lossy(),
        );
        let (selection, max_tokens) =
            auxiliary_selection(self.directory.as_deref(), job.selection.clone()).await;
        let spec = rust_cli_query::AgentRunSpec {
            session: job.session.clone(),
            run: job.run.clone(),
            view: job.view.clone(),
            selection: selection.clone(),
            source: QuerySource::Side(SOURCE),
            max_tokens,
            excluded_tools: vec![EXCLUDED_TOOL.to_owned()],
            // The dream's requests are recorded, under the name `project_memory_dream`.
            skip_transcript: false,
            files: IsolatedFiles {
                read_state: job.read_state.key().clone(),
                working_directory: EnvPath::new(working_directory.clone()),
            },
        };
        let pipeline = Arc::new(
            rust_cli_tools::Pipeline::new(
                Arc::new(MemoryAgentGate {
                    root: root.clone(),
                    working_directory: working_directory.clone(),
                }),
                Arc::new(Unhooked),
            )
            .with_machines(self.environments.clone()),
        );
        let run = self.query.agent_run(spec, pipeline).await;
        let mut entries = job.history.clone();
        entries.push(Message::User(UserMessage {
            id: run.message_id(),
            content: vec![ContentBlock::Text { text: prompt }],
            origin: UserOrigin::Human,
            intent: None,
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
        }));
        let initial = entries.len();
        let host = DreamHost {
            inner: RunHost {
                run,
                usage,
                selection,
                source: SOURCE,
            },
            journal,
            root: root.clone(),
            working_directory: working_directory.clone(),
            progress,
            touched: Mutex::default(),
        };
        let scope = AgentScope {
            root: &root,
            working_directory: &working_directory,
        };
        let ending =
            run_agent_loop_in_place(&host, &mut entries, MAX_REQUESTS, &scope, cancel).await;
        match ending {
            Ending::Finished { .. } => {}
            Ending::Aborted => return Err(Failure::run("the dream was cancelled")),
            Ending::Failed(message) => return Err(Failure::run(message)),
        }
        // Cancellation before this commit boundary must not stamp a successful consolidation.
        if cancel.is_cancelled() {
            return Err(Failure::run("the dream was cancelled"));
        }
        // The journal is finalized before the lock marker is stamped, so the run record is on disk before the run reads as
        // consolidated. The run still stamps the lock when the journal cannot be finalized.
        self.finalize(dream, journal, JournalStatus::Succeeded, None)
            .await;
        let paths = host
            .touched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !paths.is_empty() {
            self.leave_update(dream, &job.session, &paths);
        }
        write_consolidated_at(Path::new(&root), Some(&slot.lease))
            .await
            .map_err(|error| Failure {
                commit: true,
                message: error.to_string(),
            })?;
        let summary = final_assistant_text(&entries[initial..])
            .unwrap_or_else(|| update_summary(paths.len()));
        Ok((summary, paths))
    }

    /// Node `createProjectMemoryUpdate` and `invalidateProjectMemoryRecallPaths`: the one-shot reminder for the session's next
    /// request, and the read state of the touched files dropped, so the next Edit of one needs a Read. A file counts as loaded
    /// when it is the index or the session has read it.
    fn leave_update(&self, dream: &DreamSupport, session: &SessionId, paths: &[String]) {
        let machine = MachineName::primary();
        let in_context_paths = paths
            .iter()
            .filter(|path| {
                Path::new(path.as_str())
                    .file_name()
                    .is_some_and(|name| name == "MEMORY.md")
                    || self.read_files.get_at(session, &machine, path).is_some()
            })
            .cloned()
            .collect();
        dream.updates.set(
            session,
            MemoryUpdate {
                paths: paths.to_vec(),
                in_context_paths,
                summary: update_summary(paths.len()),
            },
        );
        for path in paths {
            self.read_files
                .remove_at(session, &FileKey::new(machine.clone(), path));
        }
    }
}

fn journal_failed(operation: &str, error: &std::io::Error) {
    tracing::warn!(
        event = "memory.dream.journal.failed",
        operation,
        error = %error,
        "the dream journal could not be written"
    );
}

/// The loop's host for a dream: the extraction's request host, with the snapshot and the progress label of the calls around it.
struct DreamHost<'a> {
    inner: RunHost,
    journal: Option<&'a JournalHandle>,
    root: String,
    working_directory: String,
    progress: Arc<dyn DreamProgress>,
    /// Every path a call touched, in first-seen order (Node `touchedPaths`).
    touched: Mutex<Vec<String>>,
}

#[async_trait]
impl AgentHost for DreamHost<'_> {
    async fn render(&self, entries: &[Message]) -> Result<ModelRequest, String> {
        self.inner.render(entries).await
    }

    async fn generate(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<Reply, ModelError> {
        self.inner.generate(request, cancel).await
    }

    fn knows(&self, tool: &str) -> bool {
        self.inner.knows(tool)
    }

    async fn execute(&self, calls: Vec<AgentCall>, cancel: &CancellationToken) -> Vec<Executed> {
        let scope = AgentScope {
            root: &self.root,
            working_directory: &self.working_directory,
        };
        for call in &calls {
            for path in dream_touched_paths(&call.name, &call.input, &scope) {
                {
                    let mut touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
                    if !touched.contains(&path) {
                        touched.push(path.clone());
                    }
                }
                // The snapshot is durable before the batch runs, so a crash mid-tool still leaves the pre-change state on record.
                // A missing snapshot loses undo for this file, not the run.
                if let Some(journal) = self.journal
                    && let Err(error) = journal.snapshot_before_first_touch(Path::new(&path)).await
                {
                    journal_failed("snapshot", &error);
                }
            }
            self.progress
                .activity(activity_label(&call.name, &call.input));
        }
        self.inner.execute(calls, cancel).await
    }

    fn message_id(&self) -> MessageId {
        self.inner.message_id()
    }

    fn request_started(&self, index: usize) {
        self.progress.activity(request_label(index));
    }
}

#[cfg(test)]
#[path = "memory_dream_tests.rs"]
mod tests;
