//! Fork: `session/close` with `expectedPersistence` (Node `shouldCloseSessionForExpectedPersistence`,
//! specs/fork-agent-runtime-selection.md "Draft prewarm in Rust mode"): a deferred close drops a
//! draft and closes its actor; a stored session answers `closed: false`, and the reverse for
//! `immediate`.

use std::collections::HashSet;
use std::sync::Mutex as StdMutex;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use rust_cli_base::TaskScope;
use rust_cli_kernel_api::metering::{ActivityQuery, ActivityStats, RequestStats, SessionMetering};
use rust_cli_kernel_api::session_api::{
    Ack as KernelAck, CommandEnvelope, CreateSession, SequencedEvent, SessionHandle, SessionView,
};
use rust_cli_kernel_api::store::{
    FrontendRecord, SessionFilter, SessionKind, SessionMeta, SessionSummary, StoreError,
    StoreQueries,
};
use rust_cli_kernel_api::testing::{FixedClock, HandleOverride, selection};
use rust_cli_protocol_core::connection::{self, Options};

use super::*;

/// What the store and the actor saw, in order (`persist`, `send`).
type Log = Arc<StdMutex<Vec<&'static str>>>;

/// The store's draft set: the only part of the queries `session/close` and admission read.
#[derive(Default)]
struct DraftQueries {
    drafts: StdMutex<HashSet<String>>,
    dropped: StdMutex<HashSet<String>>,
    /// The next `persist_for_input` fails as a full disk would.
    fail_persist: std::sync::atomic::AtomicBool,
    /// The input text of each admission.
    inputs: StdMutex<Vec<String>>,
    /// The title the next admission reports as written.
    admitted_title: StdMutex<Option<String>>,
    log: Log,
    /// Fork (completedActivityCount): the `subagent_rows` / `subagent_children` documents; `None` is unsupported.
    subagent_docs: StdMutex<Option<(Value, Value)>>,
}

fn unsupported<T>() -> Result<T, StoreError> {
    Err(StoreError::Unsupported {
        what: "test double".to_owned(),
    })
}

#[async_trait]
impl StoreQueries for DraftQueries {
    async fn metering(&self, _session: &SessionId) -> Result<SessionMetering, StoreError> {
        unsupported()
    }

    async fn request_stats(&self, _session: &SessionId) -> Result<RequestStats, StoreError> {
        unsupported()
    }

    async fn activity(&self, _query: ActivityQuery) -> Result<ActivityStats, StoreError> {
        unsupported()
    }

    async fn put_record(
        &self,
        _session: &SessionId,
        _record: &FrontendRecord,
    ) -> Result<(), StoreError> {
        unsupported()
    }

    async fn records(
        &self,
        _session: &SessionId,
        _kind: &str,
    ) -> Result<Vec<FrontendRecord>, StoreError> {
        Ok(Vec::new())
    }

    async fn subagent_rows(&self, _session: &SessionId) -> Result<Value, StoreError> {
        match &*self.subagent_docs.lock_unpoisoned() {
            Some((rows, _)) => Ok(rows.clone()),
            None => unsupported(),
        }
    }

    async fn subagent_children(&self, _ids: Vec<String>) -> Result<Value, StoreError> {
        match &*self.subagent_docs.lock_unpoisoned() {
            Some((_, children)) => Ok(children.clone()),
            None => unsupported(),
        }
    }

    async fn is_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        Ok(self.drafts.lock_unpoisoned().contains(session.as_str()))
    }

    async fn discard_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        let dropped = self.drafts.lock_unpoisoned().remove(session.as_str());
        if dropped {
            self.dropped
                .lock_unpoisoned()
                .insert(session.as_str().to_owned());
        }
        Ok(dropped)
    }

    async fn is_rowless_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        Ok(self.drafts.lock_unpoisoned().contains(session.as_str())
            || self.dropped.lock_unpoisoned().contains(session.as_str()))
    }

    async fn persist_for_input(
        &self,
        session: &SessionId,
        input: &str,
    ) -> Result<rust_cli_kernel_api::store::Admission, StoreError> {
        self.inputs.lock_unpoisoned().push(input.to_owned());
        if self
            .fail_persist
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            return Err(StoreError::Storage {
                message: "database or disk is full: /home/u/.zcode/cli/db/db.sqlite".to_owned(),
            });
        }
        if self.dropped.lock_unpoisoned().contains(session.as_str()) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        let held = self.drafts.lock_unpoisoned().remove(session.as_str());
        if held {
            self.log.lock_unpoisoned().push("persist");
        }
        Ok(rust_cli_kernel_api::store::Admission {
            persisted: held,
            title: self.admitted_title.lock_unpoisoned().take(),
        })
    }
}

struct TestHandle {
    id: SessionId,
    view: SessionView,
    closes: StdMutex<Vec<EndReason>>,
    log: Log,
    /// Accept submits instead of answering `Duplicate`.
    accepts: std::sync::atomic::AtomicBool,
    /// Fork (completedActivityCount): the kernel's subagent table; `None` is unsupported.
    table: StdMutex<Option<Vec<rust_cli_kernel_api::panels::SubagentEntry>>>,
    /// Fork (specs/fork-rust-background-and-context-usage.md): the kernel's running background commands and the
    /// output read of an ended one; `None` entries are unsupported.
    background: StdMutex<BackgroundFixture>,
}

/// The background ledger and output read the test handle answers with.
#[derive(Default)]
struct BackgroundFixture {
    entries: Option<Vec<rust_cli_kernel_api::manage::BackgroundEntry>>,
    output: Option<rust_cli_kernel_api::panels::BashOutputRead>,
}

#[async_trait]
impl HandleOverride for TestHandle {
    fn id(&self) -> &SessionId {
        &self.id
    }

    async fn send(&self, command: CommandEnvelope) -> KernelAck {
        let entry = match command.command {
            rust_cli_kernel_api::session_api::Command::AdoptTitle { .. } => "title",
            _ => "send",
        };
        self.log.lock_unpoisoned().push(entry);
        if entry == "send" && self.accepts.load(std::sync::atomic::Ordering::Relaxed) {
            return KernelAck::Accepted {
                result: rust_cli_kernel_api::session_api::CommandResult::Done,
            };
        }
        KernelAck::Duplicate
    }

    fn subscribe(&self, _after: Option<u64>) -> BoxStream<'static, SequencedEvent> {
        stream::empty().boxed()
    }

    async fn view(&self) -> Result<SessionView, KernelError> {
        Ok(self.view.clone())
    }

    async fn close(&self, reason: EndReason) -> Vec<String> {
        self.closes.lock_unpoisoned().push(reason);
        Vec::new()
    }

    async fn background_tasks(
        &self,
    ) -> Result<Vec<rust_cli_kernel_api::manage::BackgroundEntry>, KernelError> {
        self.background
            .lock_unpoisoned()
            .entries
            .clone()
            .ok_or_else(|| KernelError::Failed {
                message: "no background tasks".to_owned(),
            })
    }

    async fn background_bash_output(
        &self,
        _task: &str,
    ) -> Result<Option<rust_cli_kernel_api::panels::BashOutputRead>, KernelError> {
        Ok(self.background.lock_unpoisoned().output.clone())
    }

    async fn subagents(
        &self,
    ) -> Result<Vec<rust_cli_kernel_api::panels::SubagentEntry>, KernelError> {
        self.table
            .lock_unpoisoned()
            .clone()
            .ok_or_else(|| KernelError::Failed {
                message: "no subagent table".to_owned(),
            })
    }
}

struct CloseKernel {
    handle: Arc<TestHandle>,
    queries: Arc<DraftQueries>,
}

#[async_trait]
impl Kernel for CloseKernel {
    fn queries(&self) -> Arc<dyn StoreQueries> {
        self.queries.clone()
    }

    /// The open `s1` stands for the created session.
    async fn create_session(&self, _request: CreateSession) -> Result<SessionId, KernelError> {
        Ok(SessionId::new("s1"))
    }

    /// createSession reads the requested id first (a reused or soft-deleted id is refused); the ids these tests
    /// create are new.
    async fn session_snapshot(&self, session: &SessionId) -> Result<SessionView, KernelError> {
        Err(KernelError::NotFound {
            session: session.clone(),
        })
    }

    async fn open_session(
        &self,
        _session: &SessionId,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        Ok(self.handle.clone())
    }

    async fn list_sessions(
        &self,
        _filter: SessionFilter,
    ) -> Result<Vec<SessionSummary>, KernelError> {
        Ok(Vec::new())
    }

    /// Like `LocalKernel::overview`: a stored session, plus the open `s1` the store has no row for.
    async fn workspace_sessions(
        &self,
        _filter: SessionFilter,
    ) -> Result<Vec<rust_cli_kernel_api::panels::WorkspaceSession>, KernelError> {
        let row = |id: &str, activity| rust_cli_kernel_api::panels::WorkspaceSession {
            summary: SessionSummary {
                id: SessionId::new(id),
                title: String::new(),
                updated_at_ms: 1000,
                created_at_ms: 1000,
                last_outcome: None,
                parent: None,
                title_source: None,
                incognito: false,
            },
            activity,
            last_reply: None,
        };
        Ok(vec![
            row("stored", None),
            row(
                "s1",
                Some(rust_cli_kernel_api::panels::SessionActivity::Ready),
            ),
        ])
    }
}

fn meta() -> SessionMeta {
    SessionMeta {
        id: SessionId::new("s1"),
        kind: SessionKind::Interactive,
        parent: None,
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/w"),
        },
        title: String::new(),
        trace: rust_cli_kernel_api::ids::TraceId::new("trace"),
        created_at_ms: 1000,
        incognito: None,
    }
}

/// An open session `s1`; `draft` says whether the store still holds it as a draft. The scope must
/// outlive the test (the session pump runs on it).
async fn open(draft: bool) -> (TaskScope, Arc<Server>, Arc<TestHandle>, Arc<DraftQueries>) {
    open_view(
        draft,
        SessionView::new(meta(), Vec::new(), selection(), PermissionMode::Default),
    )
    .await
}

/// [`open`] on a given view of `s1`.
async fn open_view(
    draft: bool,
    view: SessionView,
) -> (TaskScope, Arc<Server>, Arc<TestHandle>, Arc<DraftQueries>) {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    let log = Log::default();
    let handle = Arc::new(TestHandle {
        id: SessionId::new("s1"),
        view,
        closes: StdMutex::new(Vec::new()),
        log: log.clone(),
        accepts: std::sync::atomic::AtomicBool::new(false),
        table: StdMutex::new(None),
        background: StdMutex::default(),
    });
    let queries = Arc::new(DraftQueries {
        log,
        ..DraftQueries::default()
    });
    if draft {
        queries.drafts.lock_unpoisoned().insert("s1".to_owned());
    }
    let kernel = Arc::new(CloseKernel {
        handle: handle.clone(),
        queries: queries.clone(),
    });
    let server = Arc::new(Server::new(
        context,
        kernel,
        scope.spawner(),
        Defaults {
            selection: selection().into(),
            mode: PermissionMode::Default,
            environment: EnvironmentId::new("local"),
        },
    ));
    server.live(&SessionId::new("s1")).await.unwrap();
    (scope, server, handle, queries)
}

fn close(expected: Option<&str>) -> Value {
    match expected {
        Some(expected) => json!({"sessionId": "s1", "expectedPersistence": expected}),
        None => json!({"sessionId": "s1"}),
    }
}

#[tokio::test]
async fn a_deferred_close_drops_the_draft_and_closes_its_actor() {
    let (_scope, server, handle, queries) = open(true).await;
    let reply = server.close_session(&close(Some("deferred"))).await;
    assert_eq!(reply, json!({"closed": true}));
    assert!(queries.drafts.lock_unpoisoned().is_empty());
    assert_eq!(*handle.closes.lock_unpoisoned(), vec![EndReason::Other]);
    assert!(server.bridge.get(&SessionId::new("s1")).is_none());
}

#[tokio::test]
async fn a_deferred_close_of_a_stored_session_changes_nothing() {
    let (_scope, server, handle, _queries) = open(false).await;
    let reply = server.close_session(&close(Some("deferred"))).await;
    assert_eq!(reply, json!({"closed": false}));
    assert!(handle.closes.lock_unpoisoned().is_empty());
    assert!(server.bridge.get(&SessionId::new("s1")).is_some());
}

#[tokio::test]
async fn an_immediate_close_of_a_draft_changes_nothing() {
    let (_scope, server, handle, queries) = open(true).await;
    let reply = server.close_session(&close(Some("immediate"))).await;
    assert_eq!(reply, json!({"closed": false}));
    assert!(queries.drafts.lock_unpoisoned().contains("s1"));
    assert!(handle.closes.lock_unpoisoned().is_empty());
    assert!(server.bridge.get(&SessionId::new("s1")).is_some());
}

/// Node `isDraftSession`: a prewarm's summary stays out of the sessions index until the store
/// persists it, then the next publish lists it.
#[tokio::test]
async fn a_draft_stays_out_of_the_sessions_index_until_the_store_persists_it() {
    let (_scope, server, _handle, queries) = open(true).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    live.sink.publish_summary().await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(server.topics.live_rows("/w").is_empty());
    queries.drafts.lock_unpoisoned().clear();
    live.sink.publish_summary().await;
    for _ in 0..50 {
        if !server.topics.live_rows("/w").is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(server.topics.live_rows("/w"), vec!["s1".to_owned()]);
}

/// Node `closeSession` disposes the runtime (`closeSessionRuntime`). A bridge-only close kept the kernel actor, so
/// the session's MCP manager (and each stdio server process it owns) lived until the agent exited.
#[tokio::test]
async fn an_immediate_or_unconditional_close_of_a_stored_session_ends_its_actor() {
    for expected in [Some("immediate"), None] {
        let (_scope, server, handle, _queries) = open(false).await;
        let reply = server.close_session(&close(expected)).await;
        assert_eq!(reply, json!({"closed": true}));
        assert!(server.bridge.get(&SessionId::new("s1")).is_none());
        assert_eq!(*handle.closes.lock_unpoisoned(), vec![EndReason::Other]);
    }
}

/// Node `session/close` without `expectedPersistence` disposes the runtime; for a draft that is all
/// there is, so the draft is dropped and its actor closed.
#[tokio::test]
async fn an_unconditional_close_releases_a_draft() {
    let (_scope, server, handle, queries) = open(true).await;
    let reply = server.close_session(&close(None)).await;
    assert_eq!(reply, json!({"closed": true}));
    assert!(queries.drafts.lock_unpoisoned().is_empty());
    assert_eq!(*handle.closes.lock_unpoisoned(), vec![EndReason::Other]);
    assert!(server.bridge.get(&SessionId::new("s1")).is_none());
}

/// The bridge and the pump outlive a deferred close briefly: a flush after the drop must not publish
/// a session that has no row.
#[tokio::test]
async fn a_flush_after_a_deferred_close_does_not_publish_the_draft() {
    let (_scope, server, _handle, _queries) = open(true).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    let reply = server.close_session(&close(Some("deferred"))).await;
    assert_eq!(reply, json!({"closed": true}));
    live.sink.publish_summary().await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(server.topics.live_rows("/w").is_empty());
}

/// Node gateway `isDraftSession` filters the cold seed too: an open draft the kernel lists has no row.
#[tokio::test]
async fn the_sessions_index_seed_skips_an_open_draft() {
    let ids = |rows: Vec<Value>| -> Vec<String> {
        rows.iter()
            .map(|row| row["sessionId"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    let (_scope, server, _handle, queries) = open(true).await;
    assert_eq!(
        ids(crate::subscribe::stored_rows(&server, "/w", &[]).await),
        vec!["stored".to_owned()]
    );
    queries.drafts.lock_unpoisoned().clear();
    assert_eq!(
        ids(crate::subscribe::stored_rows(&server, "/w", &[]).await),
        vec!["stored".to_owned(), "s1".to_owned()]
    );
}

fn send_text(command: &str) -> Value {
    json!({
        "commandId": command, "clientId": "k", "sessionId": "s1", "type": "sendText",
        "payload": {"text": "hi"}, "issuedAt": 1, "baseRevision": 0, "baseLogEpoch": "e",
    })
}

/// Node `admitInputCommand`: a draft is persisted before its first input reaches the actor, so a later
/// deferred close finds no draft and cannot drop the accepted input.
#[tokio::test]
async fn the_first_input_persists_the_draft_before_the_submit() {
    let (_scope, server, handle, queries) = open(true).await;
    crate::commands::command(&server, send_text("c1"))
        .await
        .unwrap();
    assert_eq!(*handle.log.lock_unpoisoned(), vec!["persist", "send"]);
    // Node `ensureSessionPersistedForExternalActivity(input.text)`: the store titles the row from the input.
    assert_eq!(*queries.inputs.lock_unpoisoned(), vec!["hi".to_owned()]);
    let reply = server.close_session(&close(Some("deferred"))).await;
    assert_eq!(reply, json!({"closed": false}));
    assert!(queries.dropped.lock_unpoisoned().is_empty());
}

/// Node emits `SessionTitleUpdated` when the admission persists the title: the stored title reaches the session actor
/// (and so the live views) before the input, whose `UserPromptSubmit` hook may block it.
#[tokio::test]
async fn the_admitted_title_reaches_the_actor_before_the_input() {
    let (_scope, server, handle, queries) = open(true).await;
    *queries.admitted_title.lock_unpoisoned() = Some("hi".to_owned());
    crate::commands::command(&server, send_text("c1"))
        .await
        .unwrap();
    assert_eq!(
        *handle.log.lock_unpoisoned(),
        vec!["persist", "title", "send"]
    );
}

/// createSession with `firstInput` admits the input with its text, like `sendText`.
#[tokio::test]
async fn a_create_with_its_first_input_admits_the_text() {
    let (_scope, server, _handle, queries) = open(true).await;
    let ack = crate::commands::command(&server, create_with_input("c1"))
        .await
        .unwrap();
    assert_eq!(ack["status"], "accepted", "{ack}");
    assert_eq!(*queries.inputs.lock_unpoisoned(), vec!["hi".to_owned()]);
}

/// Banners for [`a_create_with_its_first_input_shows_the_trust_banners`]; counts the reads.
#[derive(Default)]
struct BannerAdmin {
    reads: StdMutex<Vec<String>>,
    /// Holds each read until the test releases it.
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl crate::fork::workspace_trust::WorkspaceAdmin for BannerAdmin {
    async fn mcp_list(
        &self,
        _target: &crate::fork::workspace_trust::WorkspaceTarget,
        _servers: Option<&[Value]>,
        _connect: bool,
    ) -> Result<Value, String> {
        Err("unused".to_owned())
    }

    async fn mcp_trust(
        &self,
        _target: &crate::fork::workspace_trust::WorkspaceTarget,
        _server: &str,
        _digest: &str,
        _trusted: bool,
    ) -> Value {
        Value::Null
    }

    async fn hook_trust_grant(
        &self,
        _target: &crate::fork::workspace_trust::WorkspaceTarget,
        _bundle_digest: &str,
        _declaration_digest: &str,
    ) -> Value {
        Value::Null
    }

    async fn admission(
        &self,
        target: &crate::fork::workspace_trust::WorkspaceTarget,
    ) -> crate::fork::workspace_trust::Admission {
        self.reads.lock_unpoisoned().push(target.path.clone());
        self.release.notified().await;
        crate::fork::workspace_trust::Admission {
            mcp: None,
            hook: Some(json!({"pendingCount": 1, "bundleDigest": "b1"})),
        }
    }
}

/// Node refreshes the trust banners on every real user input, a new session's first input included, inside the turn
/// after the input's acknowledgement: the ack never waits on the banner read.
#[tokio::test]
async fn a_create_with_its_first_input_shows_the_trust_banners() {
    let (_scope, server, handle, _queries) = open(true).await;
    handle
        .accepts
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let admin = Arc::new(BannerAdmin::default());
    server.context.set_workspace_admin(admin.clone());
    let ack = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::commands::command(&server, create_with_input("c1")),
    )
    .await
    .expect("the ack does not wait on the banner read")
    .unwrap();
    assert_eq!(ack["status"], "accepted", "{ack}");
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    let bound = std::time::Duration::from_secs(5);
    tokio::time::timeout(bound, async {
        while admin.reads.lock_unpoisoned().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the banner read starts after the ack");
    assert_eq!(*admin.reads.lock_unpoisoned(), vec!["/w".to_owned()]);
    assert!(live.sink.snapshot()["workspaceHookAdmission"].is_null());
    admin.release.notify_one();
    let banner = json!({"pendingCount": 1, "bundleDigest": "b1"});
    tokio::time::timeout(bound, async {
        while live.sink.snapshot()["workspaceHookAdmission"] != banner {
            let (done, wait) = tokio::sync::oneshot::channel();
            live.run(Box::pin(async move {
                let _ = done.send(());
            }));
            wait.await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the banner is published");
}

/// Fork: a session renamed while closed (stored `custom`) is opened again; the live sessions-index row, which
/// replaces the cold one, keeps `custom` after a live update instead of deriving `generated` from the title.
#[tokio::test]
async fn a_reopened_renamed_session_keeps_its_custom_source_in_the_live_summary() {
    let mut view = SessionView::new(meta(), Vec::new(), selection(), PermissionMode::Default);
    view.meta.title = "Renamed".into();
    view.title_source = Some(rust_cli_kernel_api::title::Source::Custom);
    let (_scope, server, _handle, _queries) = open_view(false, view).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    live.sink.publish_summary().await;
    let summary = live.sink.summary();
    assert_eq!(summary["title"], "Renamed");
    assert_eq!(summary["titleSource"], "custom");
}

/// Fork (9.61): a run's progress deltas reach the session's sessions-index row as `workflowActivity`, which the
/// sidebar's run line reads (Node `deriveSessionWorkflowActivity` over the session's `workflowRuns`).
#[tokio::test]
async fn a_workflow_run_delta_puts_the_run_on_the_sessions_index_row() {
    let (_scope, server, _handle, _queries) = open(false).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    assert!(live.sink.summary().get("workflowActivity").is_none());
    let born = json!({
        "op": "workflowRun.updated",
        "revision": 1,
        "runId": "run-1",
        "run": {
            "runId": "run-1", "toolCallId": "call-1", "status": "running", "usage": {}, "lastEventSequence": 1,
            "phaseNames": ["A"], "currentPhase": "A"
        },
        "actors": [],
        "nodes": []
    });
    live.sink.workflow_runs_changed(vec![born]).await;
    let row = live.sink.summary();
    assert_eq!(
        row["workflowActivity"]["runs"][0]["runId"], "run-1",
        "{row}"
    );
    assert_eq!(
        row["workflowActivity"]["runs"][0]["phases"],
        json!([{"name": "A", "status": "running"}])
    );
}

/// Fork (9.61): a renderer that subscribes again (a reload) gets the session's runs in its snapshot. The run deltas it
/// missed are before the snapshot's sequence, so without the key the run card has nothing to join on (Node's cold
/// snapshot carries `workflowRuns`).
#[tokio::test]
async fn a_new_subscription_snapshot_carries_the_sessions_workflow_runs() {
    let (_scope, server, _handle, _queries) = open(false).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    assert!(live.sink.snapshot().get("workflowRuns").is_none());
    let born = json!({
        "op": "workflowRun.updated",
        "revision": 1,
        "runId": "run-1",
        "run": {"runId": "run-1", "toolCallId": "call-1", "status": "running", "usage": {}, "lastEventSequence": 1},
        "actors": [],
        "nodes": []
    });
    live.sink.workflow_runs_changed(vec![born]).await;
    let snapshot = live.sink.snapshot();
    assert_eq!(snapshot["workflowRuns"]["revision"], 1, "{snapshot}");
    assert_eq!(
        snapshot["workflowRuns"]["runs"][0]["runId"], "run-1",
        "{snapshot}"
    );
}

/// A deferred close that dropped the draft first wins: the input is refused, not accepted and lost.
#[tokio::test]
async fn an_input_after_the_draft_was_dropped_is_refused() {
    let (_scope, server, handle, _queries) = open(true).await;
    server.close_session(&close(Some("deferred"))).await;
    let ack = crate::commands::command(&server, send_text("c1"))
        .await
        .unwrap();
    assert_eq!(ack["status"], "rejected", "{ack}");
    assert!(handle.log.lock_unpoisoned().is_empty());
}

fn create_with_input(command: &str) -> Value {
    json!({
        "commandId": command, "clientId": "k", "sessionId": null, "type": "createSession",
        "payload": {"sessionId": "s1", "workspaceId": "/w", "firstInput": {"text": "hi"}},
        "issuedAt": 1, "baseRevision": 0, "baseLogEpoch": "e",
    })
}

/// Node `admitInputCommand` throws when the deferred session cannot be persisted, and the command
/// fails (`fault.command.executionFailed`). An accepted createSession without the input would be
/// replayed as accepted on a retry, and the input would never reach the actor.
#[tokio::test]
async fn a_failed_persist_fails_the_create_with_its_first_input() {
    let (_scope, server, handle, queries) = open(true).await;
    queries
        .fail_persist
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let ack = crate::commands::command(&server, create_with_input("c1"))
        .await
        .unwrap();
    assert_eq!(ack["status"], "failed", "{ack}");
    assert_eq!(ack["reasonCode"], "fault.command.executionFailed", "{ack}");
    assert!(!ack.to_string().contains("db.sqlite"), "{ack}");
    let retry = crate::commands::command(&server, create_with_input("c1"))
        .await
        .unwrap();
    assert_ne!(retry["status"], "accepted", "{retry}");
    assert!(handle.log.lock_unpoisoned().is_empty());
    assert!(queries.drafts.lock_unpoisoned().contains("s1"));
}

/// The same for `sendText`: a storage failure is a failed command, not "no such session".
#[tokio::test]
async fn a_failed_persist_fails_the_input() {
    let (_scope, server, handle, queries) = open(true).await;
    queries
        .fail_persist
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let ack = crate::commands::command(&server, send_text("c1"))
        .await
        .unwrap();
    assert_eq!(ack["status"], "failed", "{ack}");
    assert_eq!(ack["reasonCode"], "fault.command.executionFailed", "{ack}");
    assert!(!ack.to_string().contains("db.sqlite"), "{ack}");
    assert!(handle.log.lock_unpoisoned().is_empty());
}

/// Counts the session-open hooks it is asked to run (9.30 item 212, 9.31 divergence 233).
#[derive(Default)]
struct CountingRuns {
    opened: std::sync::atomic::AtomicUsize,
}

impl rust_cli_kernel_api::workflow_run::WorkflowRunHost for CountingRuns {
    fn held_runs(&self) -> usize {
        0
    }

    fn close(&self) -> futures_util::future::BoxFuture<'static, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    fn session_opened(
        &self,
        _parent_session_id: &str,
    ) -> futures_util::future::BoxFuture<'static, ()> {
        self.opened
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// Two concurrent cold opens of one session make one projection, so the session-open hook runs once: the open that
/// made the projection is the only one that starts it (a concurrent caller that found the session not yet open must
/// not start a second sweep and quota scan).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_cold_opens_run_the_session_open_hook_once() {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    let runs = Arc::new(CountingRuns::default());
    context.set_workflow_runs(runs.clone());
    let handle = Arc::new(TestHandle {
        id: SessionId::new("s1"),
        view: SessionView::new(meta(), Vec::new(), selection(), PermissionMode::Default),
        closes: StdMutex::new(Vec::new()),
        log: Log::default(),
        accepts: std::sync::atomic::AtomicBool::new(false),
        table: StdMutex::new(None),
        background: StdMutex::default(),
    });
    let queries = Arc::new(DraftQueries::default());
    let kernel = Arc::new(CloseKernel { handle, queries });
    let server = Arc::new(Server::new(
        context,
        kernel,
        scope.spawner(),
        Defaults {
            selection: selection().into(),
            mode: PermissionMode::Default,
            environment: EnvironmentId::new("local"),
        },
    ));
    let (first, second) = (server.clone(), server.clone());
    let a = tokio::spawn(async move { first.live(&SessionId::new("s1")).await.is_ok() });
    let b = tokio::spawn(async move { second.live(&SessionId::new("s1")).await.is_ok() });
    assert!(a.await.unwrap() && b.await.unwrap(), "both opens succeed");

    // The hook is spawned in the background: wait for it, then give a duplicate time to show itself.
    for _ in 0..200 {
        if runs.opened.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        runs.opened.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one cold open makes the projection, so one session-open hook"
    );
}

/// The Host's frozen memory switch, counting its reads.
struct CountedSwitch(std::sync::atomic::AtomicUsize);

#[async_trait]
impl rust_cli_kernel_api::project_memory::ProjectMemorySource for CountedSwitch {
    async fn read(
        &self,
        _session: &SessionId,
    ) -> Result<rust_cli_kernel_api::project_memory::HostMemory, String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(rust_cli_kernel_api::project_memory::HostMemory {
            enabled: true,
            index_as_context: false,
        })
    }
}

/// specs/fork-rust-project-memory.md slice 1 (Node `resolveSessionStartupPreferences`): the Host's snapshot is read when
/// the session opens, before any ACK of it, so the first ACK and the first telemetry fact carry the real value, and the
/// open reads it once.
#[tokio::test]
async fn the_open_freezes_the_hosts_memory_switch_before_the_first_ack_and_fact() {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    let switch = Arc::new(CountedSwitch(Default::default()));
    context.set_project_memory(Arc::new(
        rust_cli_kernel_api::project_memory::ProjectMemoryGates::new(switch.clone()),
    ));
    let handle = Arc::new(TestHandle {
        id: SessionId::new("s1"),
        view: SessionView::new(meta(), Vec::new(), selection(), PermissionMode::Default),
        closes: StdMutex::new(Vec::new()),
        log: Log::default(),
        accepts: std::sync::atomic::AtomicBool::new(false),
        table: StdMutex::new(None),
        background: StdMutex::default(),
    });
    let kernel = Arc::new(CloseKernel {
        handle,
        queries: Arc::new(DraftQueries::default()),
    });
    let server = Server::new(
        context.clone(),
        kernel,
        scope.spawner(),
        Defaults {
            selection: selection().into(),
            mode: PermissionMode::Default,
            environment: EnvironmentId::new("local"),
        },
    );
    server.live(&SessionId::new("s1")).await.unwrap();
    // A second open of the open session does not read again.
    server.live(&SessionId::new("s1")).await.unwrap();
    assert_eq!(switch.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    let envelope: crate::inbox::Envelope = serde_json::from_value(json!({
        "commandId": "c1", "clientId": "client", "sessionId": "s1", "type": "sendText", "payload": {},
    }))
    .unwrap();
    let ack = crate::host_memory::stamp_ack(
        &context,
        &envelope,
        crate::inbox::Ack::accepted("c1", 0, None),
    );
    assert!(ack.memory_enabled, "the first ACK carries the value");
    let mut facts = vec![json!({"kind": "turn.started"})];
    crate::host_memory::stamp_facts(&context, "s1", &mut facts);
    assert_eq!(facts[0]["memoryEnabled"], json!(true));
}

/// A Host that answers late: every read waits, then says on.
struct LateSwitch(std::sync::atomic::AtomicUsize);

#[async_trait]
impl rust_cli_kernel_api::project_memory::ProjectMemorySource for LateSwitch {
    async fn read(
        &self,
        _session: &SessionId,
    ) -> Result<rust_cli_kernel_api::project_memory::HostMemory, String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        Ok(rust_cli_kernel_api::project_memory::HostMemory {
            enabled: true,
            index_as_context: false,
        })
    }
}

/// Two opens of one cold session race (a subscribe and a command): the one that did not make the projection also waits
/// for the snapshot, so both ACKs carry the real value, and the Host is asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_concurrent_open_also_waits_for_the_memory_snapshot() {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    let late = Arc::new(LateSwitch(Default::default()));
    context.set_project_memory(Arc::new(
        rust_cli_kernel_api::project_memory::ProjectMemoryGates::new(late.clone()),
    ));
    let handle = Arc::new(TestHandle {
        id: SessionId::new("s1"),
        view: SessionView::new(meta(), Vec::new(), selection(), PermissionMode::Default),
        closes: StdMutex::new(Vec::new()),
        log: Log::default(),
        accepts: std::sync::atomic::AtomicBool::new(false),
        table: StdMutex::new(None),
        background: StdMutex::default(),
    });
    let kernel = Arc::new(CloseKernel {
        handle,
        queries: Arc::new(DraftQueries::default()),
    });
    let server = Arc::new(Server::new(
        context.clone(),
        kernel,
        scope.spawner(),
        Defaults {
            selection: selection().into(),
            mode: PermissionMode::Default,
            environment: EnvironmentId::new("local"),
        },
    ));
    let envelope: crate::inbox::Envelope = serde_json::from_value(json!({
        "commandId": "c1", "clientId": "client", "sessionId": "s1", "type": "sendText", "payload": {},
    }))
    .unwrap();
    let open_then_ack =
        |server: Arc<Server>, context: Arc<Context>, envelope: crate::inbox::Envelope| {
            tokio::spawn(async move {
                server.live(&SessionId::new("s1")).await.unwrap();
                crate::host_memory::stamp_ack(
                    &context,
                    &envelope,
                    crate::inbox::Ack::accepted("c1", 0, None),
                )
                .memory_enabled
            })
        };
    let first = open_then_ack(server.clone(), context.clone(), envelope.clone());
    // The second open starts while the first one's snapshot read is still pending.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let second = open_then_ack(server.clone(), context.clone(), envelope);
    assert!(first.await.unwrap(), "the opener's ACK");
    assert!(second.await.unwrap(), "the concurrent opener's ACK");
    assert_eq!(late.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// Fork (specs/fork-rust-activity-summary.md): a run's progress delta for `status`, at `revision`.
fn run_delta(revision: u64, status: &str) -> Value {
    json!({
        "op": "workflowRun.updated",
        "revision": revision,
        "runId": "run-1",
        "run": {"runId": "run-1", "toolCallId": "call-1", "status": status, "usage": {}, "lastEventSequence": revision},
        "actors": [],
        "nodes": []
    })
}

/// Fork: one kernel turn opened by a user message of `origin`.
async fn user_turn(live: &Live, seq: u64, origin: rust_cli_kernel_api::message::UserOrigin) {
    use rust_cli_kernel_api::ids::{CommandId, MessageId, TurnId};
    use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage};
    use rust_cli_kernel_api::session_api::KernelEvent;
    use rust_cli_protocol_core::sessions::SessionSink;
    let turn = format!("turn_{seq}");
    live.event(SequencedEvent {
        seq,
        revision: seq,
        event: KernelEvent::TurnStarted {
            turn: TurnId::new(&turn),
            command: Some(CommandId::new(format!("c{seq}"))),
        },
    })
    .await;
    live.event(SequencedEvent {
        seq: seq + 1,
        revision: seq + 1,
        event: KernelEvent::MessageDone {
            message: Message::User(UserMessage {
                stall_execution: None,
                workflow_meta: None,
                epilogue_start: None,
                intent: None,
                id: MessageId::new(format!("msg_{seq}")),
                content: vec![ContentBlock::Text {
                    text: "next".into(),
                }],
                origin,
            }),
        },
    })
    .await;
}

/// Fork (specs/fork-rust-activity-summary.md rules 2 to 4, DWU-03): a real message after a stopped run folds the run
/// (the snapshot carries the boundary), and resuming the same run id releases it so its new result shows.
#[tokio::test]
async fn a_real_message_folds_a_stopped_run_and_its_resume_releases_it() {
    let (_scope, server, _handle, _queries) = open(false).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    live.sink
        .workflow_runs_changed(vec![run_delta(1, "running")])
        .await;
    live.sink
        .workflow_runs_changed(vec![run_delta(2, "stopped")])
        .await;
    assert!(
        live.sink
            .snapshot()
            .get("activitySummaryDismissed")
            .is_none()
    );

    user_turn(
        &live.sink,
        1,
        rust_cli_kernel_api::message::UserOrigin::Human,
    )
    .await;
    let boundary = live.sink.snapshot()["activitySummaryDismissed"].clone();
    assert_eq!(boundary["workflowRunIds"], json!(["run-1"]), "{boundary}");
    assert_eq!(boundary["workIds"], json!([]));
    assert_eq!(boundary["subagentIds"], json!([]));
    assert!(boundary["at"].is_u64(), "{boundary}");

    live.sink
        .workflow_runs_changed(vec![run_delta(3, "running")])
        .await;
    let released = live.sink.snapshot()["activitySummaryDismissed"].clone();
    assert_eq!(released["workflowRunIds"], json!([]), "{released}");
    assert_eq!(released["at"], boundary["at"]);
}

/// Fork (specs/fork-rust-activity-summary.md rule 2): a message the kernel wrote for the model (a continuation or
/// a notice) is not a real input and folds nothing.
#[tokio::test]
async fn a_kernel_message_does_not_fold_the_activity() {
    let (_scope, server, _handle, _queries) = open(false).await;
    let live = server.live(&SessionId::new("s1")).await.unwrap();
    live.sink
        .workflow_runs_changed(vec![run_delta(1, "stopped")])
        .await;
    user_turn(
        &live.sink,
        1,
        rust_cli_kernel_api::message::UserOrigin::Meta {
            source: "continuation".into(),
        },
    )
    .await;
    assert!(
        live.sink
            .snapshot()
            .get("activitySummaryDismissed")
            .is_none()
    );
}

#[path = "server_completed_activity_tests.rs"]
mod completed_activity;

#[path = "server_activity_cold_tests.rs"]
mod activity_cold;

#[path = "server_background_tests.rs"]
mod background;

#[path = "server_workspace_config_tests.rs"]
mod workspace_config;
