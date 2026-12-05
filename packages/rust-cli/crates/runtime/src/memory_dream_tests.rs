#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "test: a temporary memory directory prepared with the standard library"
)]
//! Fork (project memory, slice 5): the runtime host of the manual `/dream`, with the real query loop, the memory agent's own pipeline
//! and gate, the real lock marker and journal, over a scripted model.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::clock::Clock;
use rust_cli_kernel_api::dream::{
    DreamAdmission, DreamOutcome, DreamSkip, DreamSlot, DreamSource, MemoryUpdates,
};
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, MachineName, RunId, SessionId};
use rust_cli_kernel_api::memory_agent::{
    DreamJob, DreamProgress, ProjectMemoryAgents, ReadStateCopy,
};
use rust_cli_kernel_api::memory_files::MemoryFileRoots;
use rust_cli_kernel_api::metering::ActivityQuery;
use rust_cli_kernel_api::metering::CallStatus;
use rust_cli_kernel_api::model::{ModelEvent, QuerySource};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::session_ops::RunView;
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::store::{SessionWorkspace, StoreError, StoreQueries};
use rust_cli_kernel_api::testing::{
    FixedClock, ScriptedModel, SequentialIds, selection, text_response, tool_use_response,
};
use rust_cli_kernel_api::tool::{
    PromptContext, Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext,
};
use rust_cli_memory::{JournalOutcome, list_journal_runs};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::memory_agent::MemoryAgents;
use crate::memory_agent::tests::{Blocked, Rows, job as extraction_job, parts, state, user};

/// The clock stands in the past, so the transcripts written now are newer than any marker the run stamps at this time.
const NOW_MS: u64 = 1_700_000_000_000;

struct OpenRoot(PathBuf);

#[async_trait]
impl MemoryFileRoots for OpenRoot {
    async fn root(&self, _session: &SessionId) -> Option<String> {
        Some(self.0.to_string_lossy().into_owned())
    }
}

/// The shared session index: the current session and the ones a dream could read, all in the workspace `/work`.
struct Sessions {
    rows: Vec<DreamSource>,
}

fn unsupported<T>() -> Result<T, StoreError> {
    Err(StoreError::Unsupported {
        what: "test double".to_owned(),
    })
}

#[async_trait]
impl StoreQueries for Sessions {
    async fn metering(
        &self,
        _session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::SessionMetering, StoreError> {
        unsupported()
    }

    async fn request_stats(
        &self,
        _session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::RequestStats, StoreError> {
        unsupported()
    }

    async fn activity(
        &self,
        _query: ActivityQuery,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, StoreError> {
        unsupported()
    }

    async fn put_record(
        &self,
        _session: &SessionId,
        _record: &rust_cli_kernel_api::store::FrontendRecord,
    ) -> Result<(), StoreError> {
        unsupported()
    }

    async fn records(
        &self,
        _session: &SessionId,
        _kind: &str,
    ) -> Result<Vec<rust_cli_kernel_api::store::FrontendRecord>, StoreError> {
        Ok(Vec::new())
    }

    async fn session_workspace(
        &self,
        _session: &SessionId,
    ) -> Result<Option<SessionWorkspace>, StoreError> {
        Ok(Some(SessionWorkspace {
            directory: "/work".to_owned(),
            identity: None,
        }))
    }

    async fn dream_sources(&self) -> Result<Vec<DreamSource>, StoreError> {
        Ok(self.rows.clone())
    }
}

fn source(id: &str) -> DreamSource {
    DreamSource {
        id: SessionId::new(id),
        task_type: Some("interactive".to_owned()),
        workspace_id: None,
        directory: "/work".to_owned(),
        incognito: None,
    }
}

/// A `Write` that really writes the file; with `swap` it also replaces the lock marker, as another owner would.
struct Writer {
    calls: Arc<AtomicUsize>,
    swap: Option<PathBuf>,
}

#[async_trait]
impl Tool for Writer {
    fn name(&self) -> &str {
        "Write"
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }

    fn description(&self, _context: &PromptContext) -> String {
        "write".to_owned()
    }

    async fn call(
        &self,
        input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let path = input["file_path"].as_str().unwrap();
        std::fs::write(path, input["content"].as_str().unwrap()).unwrap();
        if let Some(marker) = &self.swap {
            std::fs::write(marker, r#"{"pid":1,"token":"another","status":"running"}"#).unwrap();
        }
        Ok(rust_cli_kernel_api::tool::text("written".to_owned()))
    }
}

/// The reported progress labels, in order.
#[derive(Default)]
struct Labels(Mutex<Vec<String>>);

impl DreamProgress for Labels {
    fn activity(&self, label: String) {
        self.0.lock().unwrap().push(label);
    }
}

struct Setup {
    agents: MemoryAgents,
    files: Arc<rust_cli_tools::ReadFileState>,
    updates: Arc<MemoryUpdates>,
    root: PathBuf,
    io: PathBuf,
    _dir: tempfile::TempDir,
}

/// The temporary directories of a run: the memory root and the model-io directory.
struct Dirs {
    root: PathBuf,
    io: PathBuf,
    _dir: tempfile::TempDir,
}

fn dirs() -> Dirs {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("memory");
    let io = dir.path().join("rollout");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&io).unwrap();
    Dirs {
        root,
        io,
        _dir: dir,
    }
}

fn setup(
    dirs: Dirs,
    model: Arc<dyn rust_cli_kernel_api::model::ModelPort>,
    tools: Vec<Arc<dyn Tool>>,
    rows: Vec<DreamSource>,
) -> Setup {
    let files = Arc::new(rust_cli_tools::ReadFileState::default());
    let parts = parts(model, tools);
    let environments = parts.machines.clone();
    let updates = Arc::new(MemoryUpdates::default());
    let ids: Arc<dyn rust_cli_kernel_api::clock::Ids> = Arc::new(SequentialIds::default());
    let clock: Arc<dyn Clock> = Arc::new(FixedClock(NOW_MS));
    let agents = MemoryAgents {
        query: Arc::new(rust_cli_query::QueryLoop::new(parts)),
        roots: Arc::new(OpenRoot(dirs.root.clone())),
        directory: None,
        read_files: files.clone(),
        copies: std::sync::atomic::AtomicU64::new(0),
        incognito: Default::default(),
        home: None,
        environments,
        dream: Some(DreamSupport {
            store: Arc::new(Sessions { rows }),
            model_io_dir: dirs.io.clone(),
            updates: updates.clone(),
            clock,
            ids,
        }),
    };
    Setup {
        agents,
        files,
        updates,
        root: dirs.root,
        io: dirs.io,
        _dir: dirs._dir,
    }
}

fn transcript(setup: &Setup, session: &str) {
    std::fs::write(setup.io.join(format!("model-io-{session}.jsonl")), "{}\n").unwrap();
}

fn dream_job(setup: &Setup) -> DreamJob {
    let base = extraction_job(&setup.root.to_string_lossy());
    DreamJob {
        session: SessionId::new("sess_1"),
        run: RunId::new("run_1"),
        history: vec![user("m1", "remember that deploys need approval")],
        view: RunView::new(
            PermissionMode::Default,
            WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/work"),
            },
        ),
        selection: selection(),
        working_directory: "/work".to_owned(),
        read_state: Arc::new(ReadStateCopy::shared(&base.session)),
    }
}

async fn admitted(setup: &Setup) -> DreamSlot {
    match setup
        .agents
        .dream_admit(&SessionId::new("sess_1"), false)
        .await
    {
        DreamAdmission::Admitted(slot) => *slot,
        other => panic!("not admitted: {other:?}"),
    }
}

async fn journal(root: &Path) -> Vec<rust_cli_memory::JournalRun> {
    list_journal_runs(root, 30).await.unwrap()
}

#[tokio::test]
async fn a_launch_is_admitted_or_skipped_in_nodes_order() {
    let model = Arc::new(ScriptedModel::new(Vec::new()));
    let setup = setup(
        dirs(),
        model,
        Vec::new(),
        vec![source("sess_1"), source("sess_2")],
    );
    let session = SessionId::new("sess_1");

    // A run of this session holds the lock: the skip leaves its row.
    assert!(matches!(
        setup.agents.dream_admit(&session, true).await,
        DreamAdmission::Skipped(DreamSkip::LockHeld)
    ));
    assert_eq!(
        journal(&setup.root).await[0].reason_code.as_deref(),
        Some("lock_held")
    );

    // No transcript of another session: nothing to consolidate.
    assert!(matches!(
        setup.agents.dream_admit(&session, false).await,
        DreamAdmission::Skipped(DreamSkip::NoFreshTranscripts)
    ));
    let rows = journal(&setup.root).await;
    assert!(
        rows.iter()
            .any(|run| run.reason_code.as_deref() == Some("no_new_turns"))
    );
    assert!(!setup.root.join(".consolidate-lock").exists());

    // The current session's own transcript never counts.
    transcript(&setup, "sess_1");
    assert!(matches!(
        setup.agents.dream_admit(&session, false).await,
        DreamAdmission::Skipped(DreamSkip::NoFreshTranscripts)
    ));

    // Another session's transcript: admitted, the marker is ours and running.
    transcript(&setup, "sess_2");
    let slot = admitted(&setup).await;
    assert_eq!(slot.sessions, vec!["sess_2".to_owned()]);
    let marker = std::fs::read_to_string(setup.root.join(".consolidate-lock")).unwrap();
    assert!(marker.contains(&slot.lease.token));
    assert!(marker.contains("\"status\":\"running\""));

    // A second launch finds the marker held by a live pid (this process).
    assert!(matches!(
        setup.agents.dream_admit(&session, false).await,
        DreamAdmission::Skipped(DreamSkip::LockHeld)
    ));
    setup.agents.dream_abandon(slot).await;
    assert!(!setup.root.join(".consolidate-lock").exists());
}

/// Review round 1 (item 10): the gate reads the transcript's own mtime only for a regular file (Node `stat` kind `file`), so a
/// directory that carries the transcript's name does not count.
#[tokio::test]
async fn a_directory_named_like_a_transcript_does_not_count() {
    let model = Arc::new(ScriptedModel::new(Vec::new()));
    let setup = setup(
        dirs(),
        model,
        Vec::new(),
        vec![source("sess_1"), source("sess_2")],
    );
    std::fs::create_dir(setup.io.join("model-io-sess_2.jsonl")).unwrap();
    assert!(matches!(
        setup
            .agents
            .dream_admit(&SessionId::new("sess_1"), false)
            .await,
        DreamAdmission::Skipped(DreamSkip::NoFreshTranscripts)
    ));
    assert!(!setup.root.join(".consolidate-lock").exists());
}

#[tokio::test]
async fn a_dream_without_support_or_without_a_root_is_disabled() {
    let mut without = setup(
        dirs(),
        Arc::new(ScriptedModel::new(Vec::new())),
        Vec::new(),
        vec![source("sess_1")],
    );
    without.agents.dream = None;
    assert!(matches!(
        without
            .agents
            .dream_admit(&SessionId::new("sess_1"), false)
            .await,
        DreamAdmission::Skipped(DreamSkip::Disabled)
    ));
    struct NoRoot;
    #[async_trait]
    impl MemoryFileRoots for NoRoot {
        async fn root(&self, _session: &SessionId) -> Option<String> {
            None
        }
    }
    let mut closed = setup(
        dirs(),
        Arc::new(ScriptedModel::new(Vec::new())),
        Vec::new(),
        vec![source("sess_1")],
    );
    closed.agents.roots = Arc::new(NoRoot);
    assert!(matches!(
        closed
            .agents
            .dream_admit(&SessionId::new("sess_1"), false)
            .await,
        DreamAdmission::Skipped(DreamSkip::Disabled)
    ));
    // No directory to hold a row: logged only.
    assert!(journal(&closed.root).await.is_empty());
}

fn write_script(
    path: &Path,
) -> Vec<Vec<Result<ModelEvent, rust_cli_kernel_api::model::ModelError>>> {
    vec![
        tool_use_response(
            "t1",
            "Write",
            &json!({"file_path": path.to_string_lossy(), "content": "a fact"}),
        ),
        text_response(&["Dream summary\nsecond line"]),
    ]
}

#[tokio::test]
async fn a_dream_consolidates_commits_and_leaves_the_reminder() {
    // The model writes `fact.md` and answers with a summary.
    let calls = Arc::new(AtomicUsize::new(0));
    let directories = dirs();
    let fact = directories.root.join("fact.md");
    let model = Arc::new(ScriptedModel::new(write_script(&fact)));
    let setup = setup(
        directories,
        model.clone(),
        vec![Arc::new(Writer {
            calls: calls.clone(),
            swap: None,
        })],
        vec![source("sess_1"), source("sess_2")],
    );
    // The session has read the file and the index before: both are in its context.
    let session = SessionId::new("sess_1");
    let primary = MachineName::primary();
    setup
        .files
        .set_at(&session, &primary, &fact.to_string_lossy(), state("old"));
    transcript(&setup, "sess_2");
    let slot = admitted(&setup).await;
    let labels = Arc::new(Labels::default());
    let rows = Arc::new(Rows::default());
    let outcome = setup
        .agents
        .dream_run(
            dream_job(&setup),
            slot,
            labels.clone(),
            rows.clone(),
            CancellationToken::new(),
        )
        .await;
    let DreamOutcome::Consolidated {
        summary,
        touched_paths,
    } = outcome
    else {
        panic!("not consolidated: {outcome:?}");
    };
    assert_eq!(summary, "Dream summary\nsecond line");
    assert_eq!(touched_paths, vec![fact.to_string_lossy().into_owned()]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // The requests: the dream prompt, non-streaming, recorded (not skipped), under the dream's source.
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].source,
        QuerySource::Side(SideSource::ProjectMemoryDream)
    );
    assert!(requests[0].options.non_streaming);
    assert!(!requests[0].options.skip_transcript);
    let prompt = requests[0]
        .messages
        .last()
        .unwrap()
        .content
        .iter()
        .filter_map(|content| match &content.block {
            rust_cli_kernel_api::message::ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert!(
        prompt.starts_with("# Dream: Memory Consolidation"),
        "{prompt}"
    );
    assert!(prompt.contains(&setup.root.to_string_lossy().into_owned()));
    assert!(prompt.contains(&setup.io.to_string_lossy().into_owned()));
    assert!(prompt.contains("Sessions since last consolidation (1):\n- sess_2"));

    // One usage row per request, under the dream's name.
    let rows = rows.0.lock().unwrap().clone();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.status == CallStatus::Completed
        && row.source == QuerySource::Side(SideSource::ProjectMemoryDream)));

    // The progress labels: each request, and each call with its first target.
    let labels = labels.0.lock().unwrap().clone();
    assert_eq!(
        labels,
        vec![
            "Model request 1\u{2026}".to_owned(),
            format!("Write {}", fact.to_string_lossy()),
            "Model request 2\u{2026}".to_owned(),
        ]
    );

    // The commit: the marker is `succeeded`, `.consolidated-at` exists, the journal learned one file.
    let marker = std::fs::read_to_string(setup.root.join(".consolidate-lock")).unwrap();
    assert!(marker.contains("\"status\":\"succeeded\""));
    assert!(setup.root.join(".consolidated-at").exists());
    let runs = journal(&setup.root).await;
    let learned: Vec<_> = runs
        .iter()
        .filter(|run| run.outcome == JournalOutcome::Learned)
        .collect();
    assert_eq!(learned.len(), 1);
    assert_eq!(learned[0].items.len(), 1);
    assert_eq!(learned[0].items[0].file, "fact.md");
    assert_eq!(learned[0].items[0].before, None);

    // The reminder is pending once, the touched file's read state is gone.
    let update = setup.updates.take(&session).expect("a pending update");
    assert_eq!(update.paths, vec![fact.to_string_lossy().into_owned()]);
    assert_eq!(update.in_context_paths, update.paths);
    assert_eq!(update.summary, "consolidated 1 memory file");
    assert!(setup.updates.take(&session).is_none());
    assert!(
        setup
            .files
            .get_at(&session, &primary, &fact.to_string_lossy())
            .is_none()
    );
    // A fresh run right after is refused by the cooldown (the marker is `succeeded` and young).
    transcript(&setup, "sess_2");
    assert!(matches!(
        setup.agents.dream_admit(&session, false).await,
        DreamAdmission::Skipped(DreamSkip::LockHeld)
    ));
}

#[tokio::test]
async fn a_cancelled_dream_restores_the_marker_and_fails_the_journal() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let model = Arc::new(Blocked {
        entered: entered.clone(),
    });
    let setup = setup(
        dirs(),
        model,
        Vec::new(),
        vec![source("sess_1"), source("sess_2")],
    );
    transcript(&setup, "sess_2");
    let slot = admitted(&setup).await;
    let cancel = CancellationToken::new();
    let rows = Arc::new(Rows::default());
    let run = setup.agents.dream_run(
        dream_job(&setup),
        slot,
        Arc::new(Labels::default()),
        rows.clone(),
        cancel.clone(),
    );
    let driver = async {
        entered.notified().await;
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(run, driver);
    assert!(matches!(outcome, DreamOutcome::Failed { .. }));
    // A first marker is removed, nothing is stamped, and the paid request keeps its (cancelled) row.
    assert!(!setup.root.join(".consolidate-lock").exists());
    assert!(!setup.root.join(".consolidated-at").exists());
    let rows = rows.0.lock().unwrap().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, CallStatus::Cancelled);
    let runs = journal(&setup.root).await;
    assert_eq!(runs[0].outcome, JournalOutcome::Failed);
    assert_eq!(runs[0].reason_code.as_deref(), Some("aborted"));
}

/// Review round 1: a run task that is aborted (the close gave up waiting, or the scope was dropped) is dropped at an await point,
/// where no failure path runs. The marker must still be given back, or the next dream is refused for seven days.
#[tokio::test]
async fn a_dropped_run_still_gives_the_marker_back() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let model = Arc::new(Blocked {
        entered: entered.clone(),
    });
    let setup = setup(
        dirs(),
        model,
        Vec::new(),
        vec![source("sess_1"), source("sess_2")],
    );
    transcript(&setup, "sess_2");
    let slot = admitted(&setup).await;
    assert!(setup.root.join(".consolidate-lock").exists());
    let run = setup.agents.dream_run(
        dream_job(&setup),
        slot,
        Arc::new(Labels::default()),
        Arc::new(Rows::default()),
        CancellationToken::new(),
    );
    let driver = async {
        entered.notified().await;
    };
    // The run is dropped as soon as the model request is in flight.
    tokio::select! {
        _ = run => panic!("the run cannot finish"),
        () = driver => {}
    }
    for _ in 0..200 {
        if !setup.root.join(".consolidate-lock").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!setup.root.join(".consolidate-lock").exists());
}

/// Review round 2: the cleanup owner is the slot, not the first poll of the run. A run task dropped before it was ever polled (the
/// scope refused or aborted it), and a slot dropped on the way, give the marker back as well.
#[tokio::test]
async fn an_admitted_slot_that_never_ran_gives_the_marker_back() {
    for unpolled_run in [true, false] {
        let model = Arc::new(ScriptedModel::new(Vec::new()));
        let setup = setup(
            dirs(),
            model,
            Vec::new(),
            vec![source("sess_1"), source("sess_2")],
        );
        transcript(&setup, "sess_2");
        let slot = admitted(&setup).await;
        assert!(setup.root.join(".consolidate-lock").exists());
        if unpolled_run {
            let run = setup.agents.dream_run(
                dream_job(&setup),
                slot,
                Arc::new(Labels::default()),
                Arc::new(Rows::default()),
                CancellationToken::new(),
            );
            drop(run);
        } else {
            drop(slot);
        }
        for _ in 0..200 {
            if !setup.root.join(".consolidate-lock").exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !setup.root.join(".consolidate-lock").exists(),
            "unpolled_run: {unpolled_run}"
        );
    }
}

#[tokio::test]
async fn a_lock_that_changed_owner_fails_the_commit_and_keeps_the_reminder() {
    // The Write tool also replaces the lock marker, as another runtime would after a seven day lease.
    let directories = dirs();
    let fact = directories.root.join("fact.md");
    let swap = directories.root.join(".consolidate-lock");
    let model = Arc::new(ScriptedModel::new(write_script(&fact)));
    let setup = setup(
        directories,
        model,
        vec![Arc::new(Writer {
            calls: Arc::new(AtomicUsize::new(0)),
            swap: Some(swap),
        })],
        vec![source("sess_1"), source("sess_2")],
    );
    transcript(&setup, "sess_2");
    let slot = admitted(&setup).await;
    let outcome = setup
        .agents
        .dream_run(
            dream_job(&setup),
            slot,
            Arc::new(Labels::default()),
            Arc::new(Rows::default()),
            CancellationToken::new(),
        )
        .await;
    let DreamOutcome::Failed { message } = outcome else {
        panic!("not failed: {outcome:?}");
    };
    assert_eq!(message, "Dream lock owner changed before completion");
    // The other owner's marker is left alone, nothing is stamped.
    let marker = std::fs::read_to_string(setup.root.join(".consolidate-lock")).unwrap();
    assert!(marker.contains("\"token\":\"another\""));
    assert!(!setup.root.join(".consolidated-at").exists());
    // Node leaves the pending update set (it was set before the stamp), and journals the run as failed with `commit_failed`.
    assert!(setup.updates.take(&SessionId::new("sess_1")).is_some());
    let runs = journal(&setup.root).await;
    let failed = runs
        .iter()
        .find(|run| run.outcome == JournalOutcome::Failed)
        .expect("a failed run");
    assert_eq!(failed.reason_code.as_deref(), Some("commit_failed"));
    assert_eq!(failed.items.len(), 1);
}
