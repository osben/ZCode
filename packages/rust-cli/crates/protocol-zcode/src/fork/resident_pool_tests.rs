//! The resident pool (specs/fork-rust-session-resident-pool.md): idle sessions are unloaded after 10 minutes, and above
//! 16 open sessions the least recently used idle ones are unloaded down to 8. A protected session is never unloaded.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use rust_cli_base::TaskScope;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::env_shell::BackgroundStatus;
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId, TraceId, TurnId};
use rust_cli_kernel_api::manage::{BackgroundEntry, BackgroundKind};
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::session_api::{
    Ack as KernelAck, Command, CommandEnvelope, CreateSession, EndReason, Kernel, KernelError,
    SESSION_BUSY, SequencedEvent, SessionHandle, SessionView,
};
use rust_cli_kernel_api::store::{
    SessionFilter, SessionKind, SessionMeta, SessionSummary, StoreQueries,
};
use rust_cli_kernel_api::testing::{FixedClock, HandleOverride, MemoryStore, selection};
use rust_cli_protocol_core::connection::{self, Options, Service};
use serde_json::json;

use super::*;
use crate::context::Context;
use crate::server::{Defaults, Handler, Server};

const MINUTE: Duration = Duration::from_secs(60);

/// The handle double: the actor's own answer to the release lease, the kernel's background ledger, and the `close`
/// calls it got.
struct TestHandle {
    id: SessionId,
    view: SessionView,
    refuses_lease: std::sync::atomic::AtomicBool,
    background: StdMutex<Vec<BackgroundEntry>>,
    closes: StdMutex<Vec<EndReason>>,
    /// The release lease is held; the actor ends it on close.
    leased: std::sync::atomic::AtomicBool,
    /// Holds the lease take until `let_go`, after `lease_taken` fired.
    hold_lease: std::sync::atomic::AtomicBool,
    lease_taken: tokio::sync::Notify,
    let_go: tokio::sync::Notify,
    /// Every other command the actor got while the release lease was held (the real actor rejects them).
    sent_while_leased: StdMutex<Vec<String>>,
}

#[async_trait]
impl HandleOverride for TestHandle {
    fn id(&self) -> &SessionId {
        &self.id
    }

    async fn send(&self, envelope: CommandEnvelope) -> KernelAck {
        match envelope.command {
            Command::ReserveRelease { reserved: true, .. }
                if self
                    .refuses_lease
                    .load(std::sync::atomic::Ordering::Relaxed) =>
            {
                KernelAck::Rejected {
                    reason: SESSION_BUSY.to_owned(),
                }
            }
            Command::ReserveRelease { reserved, .. } => {
                self.leased
                    .store(reserved, std::sync::atomic::Ordering::SeqCst);
                if reserved && self.hold_lease.load(std::sync::atomic::Ordering::SeqCst) {
                    self.lease_taken.notify_one();
                    self.let_go.notified().await;
                }
                KernelAck::Accepted {
                    result: Default::default(),
                }
            }
            other if self.leased.load(std::sync::atomic::Ordering::SeqCst) => {
                self.sent_while_leased
                    .lock_unpoisoned()
                    .push(format!("{other:?}"));
                KernelAck::Rejected {
                    reason: rust_cli_kernel_api::session_api::SESSION_RELEASING.to_owned(),
                }
            }
            _ => KernelAck::Duplicate,
        }
    }

    fn subscribe(&self, _after: Option<u64>) -> BoxStream<'static, SequencedEvent> {
        stream::empty().boxed()
    }

    async fn view(&self) -> Result<SessionView, KernelError> {
        Ok(self.view.clone())
    }

    async fn close(&self, reason: EndReason) -> Vec<String> {
        self.leased
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.closes.lock_unpoisoned().push(reason);
        Vec::new()
    }

    async fn background_tasks(&self) -> Result<Vec<BackgroundEntry>, KernelError> {
        Ok(self.background.lock_unpoisoned().clone())
    }
}

/// The kernel double: opens the handle of the requested session; `live_runs` are the sessions holding a workflow run.
struct PoolKernel {
    handles: HashMap<String, Arc<TestHandle>>,
    store: Arc<MemoryStore>,
    live_runs: StdMutex<HashSet<String>>,
    opens: StdMutex<Vec<String>>,
}

#[async_trait]
impl Kernel for PoolKernel {
    fn queries(&self) -> Arc<dyn StoreQueries> {
        self.store.clone()
    }

    async fn create_session(&self, _request: CreateSession) -> Result<SessionId, KernelError> {
        Err(KernelError::Unsupported {
            what: "create".to_owned(),
        })
    }

    async fn open_session(
        &self,
        session: &SessionId,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        self.opens
            .lock_unpoisoned()
            .push(session.as_str().to_owned());
        let handle =
            self.handles
                .get(session.as_str())
                .cloned()
                .ok_or_else(|| KernelError::NotFound {
                    session: session.clone(),
                })?;
        Ok(handle)
    }

    async fn session_snapshot(&self, session: &SessionId) -> Result<SessionView, KernelError> {
        self.handles
            .get(session.as_str())
            .map(|handle| handle.view.clone())
            .ok_or_else(|| KernelError::NotFound {
                session: session.clone(),
            })
    }

    async fn list_sessions(
        &self,
        _filter: SessionFilter,
    ) -> Result<Vec<SessionSummary>, KernelError> {
        Ok(Vec::new())
    }

    fn live_run_sessions(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        let live = self.live_runs.lock_unpoisoned();
        sessions
            .iter()
            .filter(|session| live.contains(session.as_str()))
            .cloned()
            .collect()
    }
}

fn meta(id: &str) -> SessionMeta {
    SessionMeta {
        id: SessionId::new(id),
        kind: SessionKind::Interactive,
        parent: None,
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/fixture/repo"),
        },
        title: String::new(),
        trace: TraceId::new("trace"),
        created_at_ms: 1000,
        incognito: None,
    }
}

fn idle(id: &str) -> SessionView {
    SessionView::new(meta(id), Vec::new(), selection(), PermissionMode::Default)
}

/// A session with a turn running, as the kernel reports one.
fn running(id: &str) -> SessionView {
    let mut view = idle(id);
    view.messages = vec![Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("m1"),
        content: vec![ContentBlock::Text {
            text: "hello".into(),
        }],
        origin: UserOrigin::Human,
    })];
    view.running_turn = Some(TurnId::new("t1"));
    view.running = true;
    view
}

struct Fixture {
    _scope: TaskScope,
    server: Arc<Server>,
    kernel: Arc<PoolKernel>,
    store: Arc<MemoryStore>,
}

impl Fixture {
    fn handle(&self, id: &str) -> &Arc<TestHandle> {
        &self.kernel.handles[id]
    }

    fn is_open(&self, id: &str) -> bool {
        self.server.bridge.get(&SessionId::new(id)).is_some()
    }

    fn closes(&self, id: &str) -> Vec<EndReason> {
        self.handle(id).closes.lock_unpoisoned().clone()
    }

    async fn sweep(&self, now: Instant) -> Vec<String> {
        sweep(&self.server, now).await
    }
}

/// The server with every session in `views` open.
async fn fixture(views: Vec<SessionView>) -> Fixture {
    let handles: HashMap<String, Arc<TestHandle>> = views
        .into_iter()
        .map(|view| {
            let id = view.meta.id.as_str().to_owned();
            let handle = TestHandle {
                id: view.meta.id.clone(),
                view,
                refuses_lease: std::sync::atomic::AtomicBool::new(false),
                background: StdMutex::new(Vec::new()),
                closes: StdMutex::new(Vec::new()),
                leased: std::sync::atomic::AtomicBool::new(false),
                hold_lease: std::sync::atomic::AtomicBool::new(false),
                lease_taken: tokio::sync::Notify::new(),
                let_go: tokio::sync::Notify::new(),
                sent_while_leased: StdMutex::new(Vec::new()),
            };
            (id, Arc::new(handle))
        })
        .collect();
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    let store = Arc::new(MemoryStore::default());
    let kernel = Arc::new(PoolKernel {
        handles: handles.clone(),
        store: store.clone(),
        live_runs: StdMutex::new(HashSet::new()),
        opens: StdMutex::new(Vec::new()),
    });
    let server = Arc::new(Server::new(
        context,
        kernel.clone(),
        scope.spawner(),
        Defaults {
            selection: selection().into(),
            mode: PermissionMode::Default,
            environment: EnvironmentId::new("local"),
        },
    ));
    let mut ids: Vec<_> = handles.keys().cloned().collect();
    ids.sort();
    for id in ids {
        server.live(&SessionId::new(&id)).await.unwrap();
    }
    Fixture {
        _scope: scope,
        server,
        kernel,
        store,
    }
}

#[tokio::test]
async fn a_session_idle_for_ten_minutes_is_unloaded() {
    let fixture = fixture(vec![idle("a")]).await;
    let t0 = Instant::now();
    assert!(fixture.sweep(t0).await.is_empty());
    assert!(fixture.sweep(t0 + 9 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
    assert!(fixture.closes("a").is_empty());

    assert_eq!(fixture.sweep(t0 + 10 * MINUTE).await, vec!["a".to_owned()]);
    assert!(!fixture.is_open("a"));
    // Ending the actor is what releases the session's MCP manager (SessionScoped::released).
    assert_eq!(fixture.closes("a"), vec![EndReason::Other]);
}

#[tokio::test]
async fn a_touch_restarts_the_clock() {
    let fixture = fixture(vec![idle("a")]).await;
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    fixture
        .server
        .resident
        .touch(&["a".to_owned()], t0 + 5 * MINUTE);
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    assert_eq!(fixture.sweep(t0 + 15 * MINUTE).await, vec!["a".to_owned()]);
}

/// Node `acquireOperation`: every protocol request for the session touches it.
#[tokio::test]
async fn a_request_for_the_session_restarts_the_clock() {
    let fixture = fixture(vec![idle("a")]).await;
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    Handler(fixture.server.clone())
        .request("session/lifecycle/getState", json!({"sessionId": "a"}))
        .await
        .expect("getState answers");
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
}

#[tokio::test]
async fn a_running_turn_keeps_the_session_and_restarts_the_clock() {
    let fixture = fixture(vec![running("a")]).await;
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert!(fixture.sweep(t0 + 30 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
    assert!(fixture.closes("a").is_empty());
}

#[tokio::test]
async fn a_refused_release_lease_keeps_the_session() {
    let fixture = fixture(vec![idle("a")]).await;
    fixture
        .handle("a")
        .refuses_lease
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
    // The refusal restarts the clock: once the actor frees, the session needs ten more idle minutes.
    fixture
        .handle("a")
        .refuses_lease
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(fixture.sweep(t0 + 11 * MINUTE).await.is_empty());
    assert!(fixture.sweep(t0 + 20 * MINUTE).await.is_empty());
    assert_eq!(fixture.sweep(t0 + 21 * MINUTE).await, vec!["a".to_owned()]);
}

#[tokio::test]
async fn a_background_task_keeps_the_session() {
    let fixture = fixture(vec![idle("a")]).await;
    fixture
        .handle("a")
        .background
        .lock_unpoisoned()
        .push(BackgroundEntry::new(
            "b1",
            BackgroundKind::Shell,
            "sleep 600",
            BackgroundStatus::Running,
        ));
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
}

#[tokio::test]
async fn a_live_workflow_run_keeps_the_session() {
    let fixture = fixture(vec![idle("a")]).await;
    fixture
        .kernel
        .live_runs
        .lock_unpoisoned()
        .insert("a".to_owned());
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
}

/// Node `hasConversationSubscribers`: a Desktop tab or a phone that shows the conversation keeps it.
#[tokio::test]
async fn a_subscriber_keeps_the_session_until_it_leaves() {
    let fixture = fixture(vec![idle("a")]).await;
    let live = fixture.server.bridge.get(&SessionId::new("a")).unwrap();
    live.sink.subscribe("sub-1", "conn-1");
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    live.sink.unsubscribe("sub-1");
    assert!(fixture.sweep(t0 + 11 * MINUTE).await.is_empty());
    assert_eq!(fixture.sweep(t0 + 21 * MINUTE).await, vec!["a".to_owned()]);
}

/// Node `persisted`: a draft has no row a cold open could resume.
#[tokio::test]
async fn a_draft_is_never_unloaded() {
    let fixture = fixture(vec![idle("a")]).await;
    fixture.store.mark_draft(&SessionId::new("a"));
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert!(fixture.sweep(t0 + 60 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
}

#[tokio::test]
async fn a_request_in_flight_keeps_the_session() {
    let fixture = fixture(vec![idle("a")]).await;
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    let _guard = fixture.server.in_flight.request(&["a".to_owned()]);
    assert!(fixture.sweep(t0 + 10 * MINUTE).await.is_empty());
    assert!(fixture.is_open("a"));
}

#[tokio::test]
async fn an_unload_never_starts_while_a_request_runs_and_holds_new_ones_until_it_ends() {
    let registry = std::sync::Arc::new(crate::fork::in_flight::InFlight::default());
    let request = registry.admit(&["a".to_owned()]).await;
    assert!(
        registry.begin_unload("a").is_none(),
        "a request in flight blocks the unload"
    );
    drop(request);
    let unloading = registry
        .begin_unload("a")
        .expect("an idle session can be unloaded");
    assert!(registry.begin_unload("a").is_none(), "one unload at a time");
    let waiter = std::sync::Arc::clone(&registry);
    let waiting = tokio::spawn(async move { drop(waiter.admit(&["a".to_owned()]).await) });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!waiting.is_finished(), "a request waits for the unload");
    // Another session's request is not held.
    drop(registry.admit(&["b".to_owned()]).await);
    drop(unloading);
    waiting.await.unwrap();
    assert!(!registry.busy("a"));
}

/// A command that arrives while the pool holds the release lease waits for the unload instead of reaching the leased
/// actor (which would reject it with `session.releasing`), then opens the session again.
#[tokio::test]
async fn a_command_during_an_unload_waits_for_it_and_never_meets_the_lease() {
    let fixture = fixture(vec![idle("a")]).await;
    let handle = fixture.handle("a").clone();
    handle
        .hold_lease
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    let server = fixture.server.clone();
    let sweeping = tokio::spawn(async move { sweep(&server, t0 + 10 * MINUTE).await });
    handle.lease_taken.notified().await;
    let server = fixture.server.clone();
    let request = tokio::spawn(async move {
        Handler(server)
            .request(
                "v4/command",
                json!({"commandId": "c-stop", "clientId": "k", "sessionId": "a", "type": "stop",
                    "issuedAt": 1, "payload": {}}),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !request.is_finished(),
        "the command waits while the unload runs"
    );
    handle.let_go.notify_one();
    assert_eq!(sweeping.await.unwrap(), vec!["a".to_owned()]);
    request.await.unwrap().expect("the command answers");
    assert!(
        handle.sent_while_leased.lock_unpoisoned().is_empty(),
        "a command reached the leased actor"
    );
    assert!(fixture.is_open("a"), "the command opened the session again");
}

/// A request that ends after the sweep read a session's clock restarts it: the sweep must not unload that session with
/// the clock it read before.
#[tokio::test]
async fn a_clock_reset_during_the_sweep_keeps_the_session() {
    let fixture = fixture(vec![idle("a"), idle("b")]).await;
    let t0 = Instant::now();
    fixture.server.resident.touch(&["a".to_owned()], t0);
    fixture
        .server
        .resident
        .touch(&["b".to_owned()], t0 + Duration::from_secs(1));
    let a = fixture.handle("a").clone();
    a.hold_lease
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let now = t0 + 11 * MINUTE;
    let server = fixture.server.clone();
    let sweeping = tokio::spawn(async move { sweep(&server, now).await });
    // "a" goes first (least recently used); "b" is used while its unload runs.
    a.lease_taken.notified().await;
    fixture.server.resident.touch(&["b".to_owned()], now);
    a.let_go.notify_one();
    assert_eq!(sweeping.await.unwrap(), vec!["a".to_owned()]);
    assert!(fixture.is_open("b"));
    assert!(fixture.closes("b").is_empty());
}

#[tokio::test]
async fn above_sixteen_open_sessions_the_oldest_idle_ones_go_down_to_eight() {
    let ids: Vec<String> = (0..17).map(|n| format!("s{n:02}")).collect();
    let fixture = fixture(ids.iter().map(|id| idle(id)).collect()).await;
    let t0 = Instant::now();
    // Each session was last used a second after the one before it; none has been idle for ten minutes.
    for (n, id) in ids.iter().enumerate() {
        fixture
            .server
            .resident
            .touch(std::slice::from_ref(id), t0 + Duration::from_secs(n as u64));
    }
    let unloaded = fixture.sweep(t0 + MINUTE).await;
    // Least recently used first, until eight remain.
    assert_eq!(unloaded, ids[..9].to_vec());
    for id in &ids[9..] {
        assert!(fixture.is_open(id), "{id} stays");
    }
    assert_eq!(fixture.server.bridge.sessions().len(), 8);
}

/// Node runs the idle timeout first and the high water mark on what is left.
/// Node sorts high water candidates by `lastUsedAt`, which a protection does not reset: sessions whose idle clocks
/// restarted together still go in the order they were last used, not by id.
#[tokio::test]
async fn the_high_water_mark_follows_last_use_after_a_protection_ends() {
    let ids: Vec<String> = (0..17).map(|n| format!("s{n:02}")).collect();
    let fixture = fixture(ids.iter().map(|id| idle(id)).collect()).await;
    let t0 = Instant::now();
    // Last use runs against the id order: s16 is the least recently used, s00 the most.
    for (n, id) in ids.iter().rev().enumerate() {
        fixture
            .server
            .resident
            .touch(std::slice::from_ref(id), t0 + Duration::from_secs(n as u64));
    }
    // Every session gets a viewer for a while, which stops all idle clocks; they restart together when it leaves.
    for id in &ids {
        let live = fixture.server.bridge.get(&SessionId::new(id)).unwrap();
        live.sink.subscribe(&format!("sub-{id}"), "conn-1");
    }
    assert!(fixture.sweep(t0 + MINUTE).await.is_empty());
    for id in &ids {
        let live = fixture.server.bridge.get(&SessionId::new(id)).unwrap();
        live.sink.unsubscribe(&format!("sub-{id}"));
    }
    let unloaded = fixture.sweep(t0 + 2 * MINUTE).await;
    let expected: Vec<String> = ids.iter().rev().take(9).cloned().collect();
    assert_eq!(unloaded, expected);
}

#[tokio::test]
async fn idle_timeouts_run_before_the_high_water_mark() {
    let ids: Vec<String> = (0..17).map(|n| format!("s{n:02}")).collect();
    let fixture = fixture(ids.iter().map(|id| idle(id)).collect()).await;
    let t0 = Instant::now();
    for (n, id) in ids.iter().enumerate() {
        fixture
            .server
            .resident
            .touch(std::slice::from_ref(id), t0 + MINUTE * n as u32);
    }
    let unloaded = fixture.sweep(t0 + 17 * MINUTE).await;
    // s00..s07 have been idle for ten minutes or more; the nine left are under the high water mark.
    assert_eq!(unloaded, ids[..8].to_vec());
    assert_eq!(fixture.server.bridge.sessions().len(), 9);
}

#[tokio::test]
async fn the_high_water_mark_never_unloads_a_protected_session() {
    let ids: Vec<String> = (0..18).map(|n| format!("s{n:02}")).collect();
    let fixture = fixture(ids.iter().map(|id| running(id)).collect()).await;
    let t0 = Instant::now();
    assert!(fixture.sweep(t0).await.is_empty());
    assert!(fixture.sweep(t0 + MINUTE).await.is_empty());
    assert_eq!(fixture.server.bridge.sessions().len(), 18);
}

#[tokio::test]
async fn an_unloaded_session_opens_again_on_the_next_request() {
    let fixture = fixture(vec![idle("a")]).await;
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    assert_eq!(fixture.sweep(t0 + 10 * MINUTE).await, vec!["a".to_owned()]);
    let opens_before = fixture.kernel.opens.lock_unpoisoned().len();
    fixture.server.live(&SessionId::new("a")).await.unwrap();
    assert!(fixture.is_open("a"));
    assert_eq!(
        fixture.kernel.opens.lock_unpoisoned().len(),
        opens_before + 1
    );
}

/// A session closed by another path (`session/close`, delete, lifecycle stop) leaves the pool's table.
#[tokio::test]
async fn a_session_closed_elsewhere_leaves_the_table() {
    let fixture = fixture(vec![idle("a")]).await;
    let t0 = Instant::now();
    fixture.sweep(t0).await;
    fixture.server.bridge.close(&SessionId::new("a"));
    fixture.sweep(t0 + MINUTE).await;
    assert!(fixture.server.resident.tracked().is_empty());
}
