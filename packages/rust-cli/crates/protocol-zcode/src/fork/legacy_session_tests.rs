//! The legacy session methods behind the Host's automation runs (specs/fork-rust-automations.md, slice 1): what reaches
//! the kernel and what the answer carries, through the protocol server with a recording kernel.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use rust_cli_base::TaskScope;
use rust_cli_kernel_api::dynamic_workflow::{DynamicWorkflowMode, DynamicWorkflowPreferences};
use rust_cli_kernel_api::ids::{EnvironmentId, SessionId, TraceId};
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::sampling::{SamplingCall, SamplingError, SamplingReply};
use rust_cli_kernel_api::session_api::{
    Ack as KernelAck, Command, CommandEnvelope, CommandResult, CreateSession, EndReason, Kernel,
    KernelError, SequencedEvent, SessionHandle, SessionView,
};
use rust_cli_kernel_api::store::{
    Admission, FrontendRecord, SessionFilter, SessionKind, SessionMeta, SessionStore,
    SessionSummary, StoreError, StoreQueries,
};
use rust_cli_kernel_api::testing::{FixedClock, HandleOverride, MemoryStore, selection};
use rust_cli_protocol_core::connection::{self, Options};
use rust_cli_protocol_core::rpc::RpcError;
use serde_json::{Value, json};

use crate::context::Context;
use crate::server::{Defaults, Server};

/// What the kernel saw, in order: `create`, `persist`, and the commands sent to a session.
type Log = Arc<StdMutex<Vec<String>>>;

struct TestHandle {
    id: SessionId,
    view: StdMutex<SessionView>,
    log: Log,
    /// The command ids, in order (the session actor dedupes by id for its whole lifetime).
    ids: Log,
    /// The actor cannot answer `view` (it stopped): the switches fall back to the projection.
    blind: std::sync::atomic::AtomicBool,
    /// The next command signals that it arrived and is applied only once released (an actor busy with it).
    gate: StdMutex<Option<Gate>>,
}

/// See [`TestHandle::gate`].
struct Gate {
    arrived: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl TestHandle {
    /// Holds the next command until the returned sender fires; the receiver answers once that command arrived.
    fn hold_next(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, arrival) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        *self.gate.lock().unwrap() = Some(Gate {
            arrived,
            release: released,
        });
        (arrival, release)
    }
}

#[async_trait]
impl HandleOverride for TestHandle {
    fn id(&self) -> &SessionId {
        &self.id
    }

    async fn send(&self, envelope: CommandEnvelope) -> KernelAck {
        let gate = self.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.arrived.send(());
            let _ = gate.release.await;
        }
        self.ids
            .lock()
            .unwrap()
            .push(envelope.id.as_str().to_owned());
        let name = match &envelope.command {
            Command::SetMode { mode } => {
                self.view.lock().unwrap().mode = *mode;
                format!("SetMode {}", mode.node_name())
            }
            Command::SetModel { selection } => {
                self.view.lock().unwrap().selection = selection.clone();
                format!(
                    "SetModel {} {}",
                    selection.model,
                    selection.reasoning.as_deref().unwrap_or("-")
                )
            }
            Command::SetPlan { enabled } => format!("SetPlan {enabled}"),
            other => format!("{other:?}"),
        };
        self.log.lock().unwrap().push(name);
        KernelAck::Accepted {
            result: CommandResult::Done,
        }
    }

    fn subscribe(&self, _after: Option<u64>) -> BoxStream<'static, SequencedEvent> {
        stream::empty().boxed()
    }

    async fn view(&self) -> Result<SessionView, KernelError> {
        if self.blind.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(KernelError::Failed {
                message: "the session actor stopped".to_owned(),
            });
        }
        Ok(self.view.lock().unwrap().clone())
    }

    async fn close(&self, _reason: EndReason) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("close {}", self.id.as_str()));
        Vec::new()
    }
}

/// The memory store, recording the draft persistence.
struct Queries {
    store: Arc<MemoryStore>,
    log: Log,
    /// The draft persistence fails (a store error at create).
    fail_persist: bool,
    /// The history import fails (a store error at the import).
    fail_import: bool,
}

#[async_trait]
impl StoreQueries for Queries {
    async fn metering(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::SessionMetering, StoreError> {
        self.store.metering(session).await
    }

    async fn request_stats(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::RequestStats, StoreError> {
        self.store.request_stats(session).await
    }

    async fn activity(
        &self,
        query: rust_cli_kernel_api::metering::ActivityQuery,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, StoreError> {
        self.store.activity(query).await
    }

    async fn put_record(
        &self,
        session: &SessionId,
        record: &FrontendRecord,
    ) -> Result<(), StoreError> {
        self.store.put_record(session, record).await
    }

    async fn records(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<FrontendRecord>, StoreError> {
        self.store.records(session, kind).await
    }

    async fn persist_for_input(
        &self,
        session: &SessionId,
        input: &str,
    ) -> Result<Admission, StoreError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("persist {} {input:?}", session.as_str()));
        if self.fail_persist {
            return Err(StoreError::Storage {
                message: "disk full".to_owned(),
            });
        }
        Ok(Admission::default())
    }

    async fn import_history(
        &self,
        session: &SessionId,
        history: &rust_cli_kernel_api::store::ImportedHistory,
    ) -> Result<(), StoreError> {
        let messages: Vec<String> = history
            .messages
            .iter()
            .map(|message| {
                format!(
                    "{}:{}:{:?}",
                    if message.assistant { "a" } else { "u" },
                    message.content,
                    message.timestamp
                )
            })
            .collect();
        self.log.lock().unwrap().push(format!(
            "import {} {:?} {:?} {:?} {}",
            session.as_str(),
            history.title,
            history.created_at,
            history.updated_at,
            messages.join(",")
        ));
        if self.fail_import {
            return Err(StoreError::Storage {
                message: "disk full".to_owned(),
            });
        }
        Ok(())
    }

    async fn import_shared_context(
        &self,
        session: &SessionId,
        import: &rust_cli_kernel_api::store::SharedContextImport,
    ) -> Result<(), StoreError> {
        self.log.lock().unwrap().push(format!(
            "import-shared {} {:?} {:?} {:?} {}",
            session.as_str(),
            import.title,
            import.created_at,
            import.markdown,
            serde_json::Value::Object(import.provenance.clone())
        ));
        if self.fail_import {
            return Err(StoreError::Storage {
                message: "disk full".to_owned(),
            });
        }
        Ok(())
    }

    async fn discard_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("discard {}", session.as_str()));
        Ok(true)
    }
}

pub(crate) struct TestKernel {
    store: Arc<MemoryStore>,
    handles: StdMutex<HashMap<SessionId, Arc<TestHandle>>>,
    created: StdMutex<HashMap<SessionId, (ModelSelection, PermissionMode)>>,
    log: Log,
    ids: Log,
    fail_persist: std::sync::atomic::AtomicBool,
    fail_import: std::sync::atomic::AtomicBool,
    /// Fork (F7 PR 2): how `sample_model` answers; unset, it refuses as a kernel without sampling does.
    sampling: StdMutex<Option<TestSampling>>,
    /// Fork (F7 PR 2): notified when a held `sample_model` call starts waiting for its cancel.
    sampling_started: tokio::sync::Notify,
}

/// Fork (F7 PR 2): the model answer of a test kernel.
#[derive(Clone)]
pub(crate) enum TestSampling {
    Reply(String),
    /// Fork (F7 PR 2): a reply as given, to check the kernel reply's shape.
    Raw(SamplingReply),
    /// Waits until the call is cancelled, as a model that never answers.
    Hold,
}

impl TestKernel {
    pub(crate) fn set_sampling(&self, behavior: TestSampling) {
        *self.sampling.lock().unwrap() = Some(behavior);
    }

    pub(crate) async fn sampling_started(&self) {
        self.sampling_started.notified().await;
    }
}

impl TestKernel {
    fn handle(&self, id: &SessionId) -> Result<Arc<TestHandle>, KernelError> {
        if let Some(handle) = self.handles.lock().unwrap().get(id) {
            return Ok(handle.clone());
        }
        let meta = self.store.meta(id).ok_or_else(|| KernelError::NotFound {
            session: id.clone(),
        })?;
        let (chosen, mode) = self
            .created
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or((selection(), PermissionMode::Default));
        let handle = Arc::new(TestHandle {
            id: id.clone(),
            view: StdMutex::new(SessionView::new(meta, Vec::new(), chosen, mode)),
            log: self.log.clone(),
            ids: self.ids.clone(),
            blind: std::sync::atomic::AtomicBool::new(false),
            gate: StdMutex::new(None),
        });
        self.handles
            .lock()
            .unwrap()
            .insert(id.clone(), handle.clone());
        Ok(handle)
    }

    fn stored(&self, id: &str) {
        let meta = SessionMeta {
            id: SessionId::new(id),
            kind: SessionKind::Interactive,
            parent: None,
            workspace: rust_cli_kernel_api::env::WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: rust_cli_kernel_api::env::EnvPath::new("/w"),
            },
            title: "Stored".to_owned(),
            trace: TraceId::new("trace"),
            created_at_ms: 1000,
            incognito: None,
        };
        futures_util::FutureExt::now_or_never(self.store.create(meta))
            .expect("the memory store answers at once")
            .unwrap();
    }
}

#[async_trait]
impl Kernel for TestKernel {
    async fn sample_model(&self, call: SamplingCall) -> Result<SamplingReply, SamplingError> {
        let behavior = self.sampling.lock().unwrap().clone();
        match behavior {
            Some(TestSampling::Reply(text)) => Ok(SamplingReply {
                model: "test-model".to_owned(),
                text,
                stop_reason: "endTurn".to_owned(),
            }),
            Some(TestSampling::Raw(reply)) => Ok(reply),
            Some(TestSampling::Hold) => {
                self.sampling_started.notify_one();
                call.cancel.cancelled().await;
                Err(SamplingError::Cancelled)
            }
            None => Err(KernelError::Unsupported {
                what: "MCP App sampling".to_owned(),
            }
            .into()),
        }
    }

    fn queries(&self) -> Arc<dyn StoreQueries> {
        Arc::new(Queries {
            store: self.store.clone(),
            log: self.log.clone(),
            fail_persist: self.fail_persist.load(std::sync::atomic::Ordering::SeqCst),
            fail_import: self.fail_import.load(std::sync::atomic::Ordering::SeqCst),
        })
    }

    async fn create_session(&self, request: CreateSession) -> Result<SessionId, KernelError> {
        let id = request.id.unwrap_or_else(|| SessionId::new("generated"));
        self.log.lock().unwrap().push(format!(
            "create {} {} {} {}",
            id.as_str(),
            request.selection.model,
            request.selection.reasoning.as_deref().unwrap_or("-"),
            request.mode.node_name()
        ));
        self.created
            .lock()
            .unwrap()
            .insert(id.clone(), (request.selection, request.mode));
        let meta = SessionMeta {
            id: id.clone(),
            kind: SessionKind::Interactive,
            parent: None,
            workspace: request.workspace,
            title: String::new(),
            trace: TraceId::new("trace"),
            created_at_ms: 1000,
            incognito: request.incognito,
        };
        self.store
            .create(meta)
            .await
            .map_err(|error| KernelError::Failed {
                message: error.to_string(),
            })?;
        Ok(id)
    }

    async fn open_session(
        &self,
        session: &SessionId,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        Ok(self.handle(session)?)
    }

    async fn list_sessions(
        &self,
        _filter: SessionFilter,
    ) -> Result<Vec<SessionSummary>, KernelError> {
        Ok(Vec::new())
    }

    async fn session_snapshot(&self, session: &SessionId) -> Result<SessionView, KernelError> {
        HandleOverride::view(self.handle(session)?.as_ref()).await
    }
}

/// The server with the [`Levels`] model directory (the Host always has one).
pub(crate) fn server() -> (TaskScope, Arc<Server>, Arc<TestKernel>) {
    let (scope, server, kernel) = server_without_directory();
    server.context.set_models(Arc::new(Levels));
    (scope, server, kernel)
}

/// The server before any model directory is known: the catalog is empty.
fn server_without_directory() -> (TaskScope, Arc<Server>, Arc<TestKernel>) {
    let kernel = Arc::new(TestKernel {
        store: Arc::new(MemoryStore::default()),
        handles: StdMutex::new(HashMap::new()),
        created: StdMutex::new(HashMap::new()),
        log: Arc::new(StdMutex::new(Vec::new())),
        ids: Arc::new(StdMutex::new(Vec::new())),
        fail_persist: std::sync::atomic::AtomicBool::new(false),
        fail_import: std::sync::atomic::AtomicBool::new(false),
        sampling: StdMutex::new(None),
        sampling_started: tokio::sync::Notify::new(),
    });
    let (scope, server) = server_over(kernel.clone());
    (scope, server, kernel)
}

/// A server over the given kernel, with an empty model directory. A process restart builds its new server here, over the
/// store the old one wrote.
pub(crate) fn server_over(kernel: Arc<TestKernel>) -> (TaskScope, Arc<Server>) {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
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
    (scope, server)
}

const WORKSPACE: &str = "/w";

/// The Host's create for an automation run (`zcodeTaskServiceAdapter.createTask` with an `automationId`).
pub(crate) fn automation_create(id: &str) -> Value {
    json!({
        "sessionId": id,
        "workspace": {"workspacePath": WORKSPACE, "workspaceKey": WORKSPACE},
        "mode": "edit",
        "model": {"providerId": "p", "modelId": "m2", "options": {"reasoningLevel": "low"}},
        "thoughtLevel": "high",
        "persistence": "deferred",
        "titleGenerationEnabled": false,
        "mcpServers": [],
    })
}

/// The method as the connection runs it: the inbound schema first, then the dispatch.
pub(crate) async fn call(server: &Server, method: &str, params: Value) -> Result<Value, RpcError> {
    crate::inbound::Inbound::get().method(method, &params)?;
    server
        .dispatch(method, params)
        .await
        .map(|reply| reply.result)
}

fn log(kernel: &TestKernel) -> Vec<String> {
    kernel.log.lock().unwrap().clone()
}

#[tokio::test]
async fn an_automation_create_leaves_a_draft_with_the_requested_config_and_no_titles() {
    let (_scope, server, kernel) = server();
    let snapshot = call(&server, "session/create", automation_create("run_s1"))
        .await
        .unwrap();
    assert_eq!(
        log(&kernel),
        vec![
            "create run_s1 m2 high edit".to_owned(),
            "DisableTitleGeneration".to_owned(),
        ],
        "deferred: no persistence before the first input"
    );
    assert_eq!(snapshot["session"]["sessionId"], "run_s1");
    assert_eq!(snapshot["session"]["status"], "idle");
    assert_eq!(snapshot["session"]["workspace"]["workspacePath"], WORKSPACE);
    assert_eq!(snapshot["settings"]["mode"]["current"], "edit");
    assert_eq!(
        snapshot["settings"]["model"]["current"],
        json!({"providerId": "p", "modelId": "m2", "options": {"reasoningLevel": "high"}})
    );
    assert_eq!(snapshot["messages"], json!([]));
}

#[tokio::test]
async fn an_immediate_create_persists_the_session_and_keeps_titles() {
    let (_scope, server, kernel) = server();
    let mut params = automation_create("s2");
    params["persistence"] = json!("immediate");
    params
        .as_object_mut()
        .unwrap()
        .remove("titleGenerationEnabled");
    call(&server, "session/create", params).await.unwrap();
    assert_eq!(
        log(&kernel),
        vec![
            "create s2 m2 high edit".to_owned(),
            "persist s2 \"\"".to_owned()
        ]
    );
    // Node's default persistence is immediate.
    let mut params = automation_create("s3");
    params.as_object_mut().unwrap().remove("persistence");
    call(&server, "session/create", params).await.unwrap();
    assert!(log(&kernel).contains(&"persist s3 \"\"".to_owned()));
}

/// A failed persistence at an immediate create leaves no half-created id: the draft is discarded, the runtime closed
/// and the bridge entry dropped, so the Host's retry with the same id is not refused as existing.
#[tokio::test]
async fn a_failed_immediate_persistence_leaves_no_session_behind() {
    let (_scope, server, kernel) = server();
    kernel
        .fail_persist
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut params = automation_create("s3");
    params["persistence"] = json!("immediate");
    let error = call(&server, "session/create", params).await.unwrap_err();
    // A storage error can name the storage path: the Host gets a generic text.
    assert!(!error.message.contains("disk full"), "{error:?}");
    assert!(error.message.contains("persisting"), "{error:?}");
    assert_eq!(
        log(&kernel),
        vec![
            "create s3 m2 high edit".to_owned(),
            "DisableTitleGeneration".to_owned(),
            "persist s3 \"\"".to_owned(),
            "discard s3".to_owned(),
            "close s3".to_owned(),
        ]
    );
    assert!(server.bridge.get(&SessionId::new("s3")).is_none());
    // The open announced `ready`; the teardown announces `unloaded` (one more revision).
    assert_eq!(
        server.lifecycles.current(&SessionId::new("s3"), "-")["revision"],
        2
    );
}

#[tokio::test]
async fn an_existing_id_is_refused() {
    let (_scope, server, kernel) = server();
    kernel.stored("taken");
    let error = call(&server, "session/create", automation_create("taken"))
        .await
        .unwrap_err();
    assert_eq!(error.code, -32602);
    assert!(
        error.message.contains("sessionId already exists"),
        "{error:?}"
    );
    assert!(log(&kernel).is_empty(), "{:?}", log(&kernel));
}

#[tokio::test]
async fn fields_the_agent_cannot_honour_refuse_the_create_before_the_kernel() {
    let (_scope, server, kernel) = server();
    for (field, value) in [
        ("toolDenylist", json!(["Bash"])),
        ("toolAllowlist", json!(["Read"])),
        ("parentSessionId", json!("p1")),
        ("executionWorktree", json!({"path": "/w/wt"})),
    ] {
        let mut params = automation_create("s4");
        params[field] = value;
        let error = call(&server, "session/create", params).await.unwrap_err();
        assert_eq!(error.code, -32602, "{field}");
        assert!(error.message.contains(field), "{error:?}");
        assert!(
            !error.message.contains("nrecognized"),
            "the Host's compatibility retry must not drop {field}"
        );
    }
    // Empty lists limit nothing.
    let mut params = automation_create("s5");
    params["toolDenylist"] = json!([]);
    call(&server, "session/create", params).await.unwrap();
    assert_eq!(log(&kernel)[0], "create s5 m2 high edit");
    // An unknown key is the schema's (strict) refusal.
    let mut params = automation_create("s6");
    params["unknownField"] = json!(1);
    assert_eq!(
        call(&server, "session/create", params)
            .await
            .unwrap_err()
            .code,
        -32602
    );
}

#[tokio::test]
async fn resume_opens_a_stored_session_and_a_missing_one_is_the_read_error() {
    let (_scope, server, kernel) = server();
    kernel.stored("cold");
    let snapshot = call(
        &server,
        "session/resume",
        json!({"sessionId": "cold", "workspace": {"workspacePath": WORKSPACE, "workspaceKey": WORKSPACE},
               "thoughtLevel": "high", "mcpServers": []}),
    )
    .await
    .unwrap();
    assert_eq!(snapshot["session"]["sessionId"], "cold");
    assert_eq!(snapshot["session"]["title"], "Stored");
    assert!(
        server.bridge.get(&SessionId::new("cold")).is_some(),
        "now live"
    );
    // The live session answers again.
    call(&server, "session/resume", json!({"sessionId": "cold"}))
        .await
        .unwrap();

    let missing = call(&server, "session/resume", json!({"sessionId": "nope"}))
        .await
        .unwrap_err();
    let read = crate::legacy::read(&server, &json!({"sessionId": "nope"}))
        .await
        .unwrap_err();
    assert_eq!((missing.code, missing.message), (read.code, read.message));
}

#[tokio::test]
async fn set_mode_thought_and_model_switch_the_live_session() {
    let (_scope, server, kernel) = server();
    kernel.stored("s7");
    let snapshot = call(
        &server,
        "session/setMode",
        json!({"sessionId": "s7", "mode": "auto"}),
    )
    .await
    .unwrap();
    assert_eq!(snapshot["settings"]["mode"]["current"], "auto");
    call(
        &server,
        "session/setModel",
        json!({"sessionId": "s7", "model": {"providerId": "p", "modelId": "m9"}}),
    )
    .await
    .unwrap();
    call(
        &server,
        "session/setThoughtLevel",
        json!({"sessionId": "s7", "thoughtLevel": "max"}),
    )
    .await
    .unwrap();
    assert_eq!(
        log(&kernel),
        vec![
            "SetMode auto".to_owned(),
            "SetModel m9 -".to_owned(),
            "SetModel m9 max".to_owned(),
        ],
        "setThoughtLevel keeps the model the session holds, not a projection that has not seen the switch yet"
    );
    let missing = call(
        &server,
        "session/setMode",
        json!({"sessionId": "nope", "mode": "build"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing.code, crate::server::SESSION_UNAVAILABLE);
}

/// Node `updateOffPeakToolPolicy` answers the policy it stored (`enabled: params.enabled`); the off-peak tools follow it
/// for the sessions without their own flag (slice 3 layer B).
#[tokio::test]
async fn the_off_peak_tool_policy_answers_the_policy_it_stored() {
    let (_scope, server, _kernel) = server();
    let workspace = json!({"workspacePath": WORKSPACE, "workspaceKey": WORKSPACE});
    for enabled in [true, false] {
        let reply = call(
            &server,
            "workspace/updateOffPeakToolPolicy",
            json!({"workspace": workspace, "enabled": enabled}),
        )
        .await
        .unwrap();
        assert_eq!(reply, json!({"workspace": workspace, "enabled": enabled}));
    }
}

/// W1 and W9b-1 (specs/fork-rust-workflow-engine.md 9.2, 9.54): the Host's dynamic-workflow fact is cached (Node
/// `updateDynamicWorkflowPolicy`: the mode is cleared when disabled), and the answer is the resolved gate, which follows
/// the cached fact as Node's reply does.
#[tokio::test]
async fn the_dynamic_workflow_policy_caches_the_host_fact_and_answers_with_it() {
    let (_scope, server, _kernel) = server();
    let workspace = json!({"workspacePath": WORKSPACE, "workspaceKey": WORKSPACE});
    let reply = call(
        &server,
        "workspace/updateDynamicWorkflowPolicy",
        json!({"workspace": workspace, "enabled": true, "mode": "onDemand"}),
    )
    .await
    .unwrap();
    assert_eq!(reply, json!({"workspace": workspace, "enabled": true}));
    let mut expected = DynamicWorkflowPreferences::default();
    expected.set(true, Some(DynamicWorkflowMode::OnDemand));
    assert_eq!(server.dynamic_workflow_preferences(), expected);
    let disabled_reply = call(
        &server,
        "workspace/updateDynamicWorkflowPolicy",
        json!({"workspace": workspace, "enabled": false, "mode": "onDemand"}),
    )
    .await
    .unwrap();
    assert_eq!(
        disabled_reply,
        json!({"workspace": workspace, "enabled": false})
    );
    let mut disabled = DynamicWorkflowPreferences::default();
    disabled.set(false, None);
    assert_eq!(server.dynamic_workflow_preferences(), disabled);
}

/// W9b-1 (9.54): a session created after the Host enables the gate records it open with no create parameters: the
/// record reads the cached fact (Node `resolveDynamicWorkflowRuntimeGate` with the parameters absent).
#[tokio::test]
async fn a_session_created_after_the_host_enables_the_gate_records_it_open() {
    let (_scope, server, _kernel) = server();
    let workspace = json!({"workspacePath": WORKSPACE, "workspaceKey": WORKSPACE});
    call(
        &server,
        "workspace/updateDynamicWorkflowPolicy",
        json!({"workspace": workspace, "enabled": true}),
    )
    .await
    .unwrap();
    let created = crate::commands::command(
        &server,
        json!({
            "commandId": "create-gate-on", "clientId": "k", "sessionId": null, "type": "createSession",
            "payload": {"sessionId": "gate-on", "workspaceId": WORKSPACE},
            "issuedAt": 1, "baseRevision": 0, "baseLogEpoch": "e",
        }),
    )
    .await
    .expect("the create answers");
    assert_eq!(created["status"], json!("accepted"), "{created}");
    let gate = server
        .dynamic_workflow_gate(&rust_cli_kernel_api::ids::SessionId::new("gate-on"))
        .expect("the record is written");
    assert!(gate.enabled, "the Host's enabled fact opens the record");
}

/// Each legacy call is its own command: the session actor dedupes command ids for its whole lifetime, so a repeated
/// switch must not answer `Duplicate`.
#[tokio::test]
async fn repeated_switches_are_separate_commands() {
    let (_scope, server, kernel) = server();
    kernel.stored("s8");
    for mode in ["auto", "edit", "auto"] {
        call(
            &server,
            "session/setMode",
            json!({"sessionId": "s8", "mode": mode}),
        )
        .await
        .unwrap();
    }
    for level in ["low", "high"] {
        call(
            &server,
            "session/setThoughtLevel",
            json!({"sessionId": "s8", "thoughtLevel": level}),
        )
        .await
        .unwrap();
    }
    for model in ["m1", "m2"] {
        call(
            &server,
            "session/setModel",
            json!({"sessionId": "s8", "model": {"providerId": "p", "modelId": model}}),
        )
        .await
        .unwrap();
    }
    let ids = kernel.ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 7, "{ids:?}");
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "{ids:?}");
    assert_eq!(
        log(&kernel),
        vec![
            "SetMode auto",
            "SetMode edit",
            "SetMode auto",
            &format!("SetModel {} low", selection().model),
            &format!("SetModel {} high", selection().model),
            "SetModel m1 -",
            "SetModel m2 -",
        ]
    );
}

/// A switch back to the value the projection still shows (its event has not arrived) is a real switch: "unchanged" is
/// decided from the session's own view, not from the lagging projection.
#[tokio::test]
async fn a_switch_back_before_the_event_is_not_unchanged() {
    let (_scope, server, kernel) = server();
    kernel.stored("s11");
    let original = selection().model;
    for model in ["m9", original.as_str()] {
        call(
            &server,
            "session/setModel",
            json!({"sessionId": "s11", "model": {"providerId": selection().provider, "modelId": model}}),
        )
        .await
        .unwrap();
    }
    for mode in ["auto", "build"] {
        call(
            &server,
            "session/setMode",
            json!({"sessionId": "s11", "mode": mode}),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        log(&kernel),
        vec![
            "SetModel m9 -".to_owned(),
            format!("SetModel {original} -"),
            "SetMode auto".to_owned(),
            "SetMode build".to_owned(),
        ]
    );
}

/// A duplicate or stale acknowledgement carries no message: the legacy error names the reason instead of being empty.
#[test]
fn a_duplicate_or_stale_ack_is_an_error_with_a_reason() {
    use crate::inbox::{Ack, Status};
    for status in [Status::Duplicate, Status::Stale] {
        let mut ack = Ack::accepted("c1", 0, None);
        ack.status = status;
        ack.reason_code = Some("command.alreadySeen".to_owned());
        let error = super::ack_result(ack).unwrap_err();
        // The reason code is kept verbatim (camelCase), only the status is lowercased.
        let status_name = format!("{status:?}").to_lowercase();
        assert_eq!(
            error.message,
            format!("the command was {status_name}: command.alreadySeen")
        );
    }
    let mut ack = Ack::accepted("c1", 0, None);
    ack.status = Status::Duplicate;
    assert!(!super::ack_result(ack).unwrap_err().message.is_empty());
}

/// `thoughtLevel` without `model` is the level of the default model (the one the create would pick), not dropped.
#[tokio::test]
async fn a_thought_level_without_a_model_applies_to_the_default_model() {
    let (_scope, server, kernel) = server();
    let mut params = automation_create("s9");
    params.as_object_mut().unwrap().remove("model");
    call(&server, "session/create", params).await.unwrap();
    assert_eq!(
        log(&kernel)[0],
        format!("create s9 {} high edit", selection().model)
    );
}

/// The model directory of the tests: the default model offers `off`/`high`, `p/m2` `low`/`high`, `p/m3` only `low`.
pub(crate) struct Levels;

#[async_trait]
impl rust_cli_kernel_api::provider::ModelDirectory for Levels {
    async fn catalog(&self) -> rust_cli_kernel_api::provider::ModelCatalog {
        let entry = |provider: &str, model: &str, levels: &[&str]| {
            rust_cli_kernel_api::provider::CatalogModel {
                capabilities: Default::default(),
                provider: provider.to_owned(),
                provider_name: "Test".to_owned(),
                model: model.to_owned(),
                protocol: rust_cli_kernel_api::provider::WireProtocol::AnthropicMessages,
                reasoning_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
                default_reasoning_level: None,
                context_window: 200_000,
                max_output_tokens: 4_096,
                connection: None,
                host: None,
            }
        };
        let main = selection();
        rust_cli_kernel_api::provider::ModelCatalog {
            revision: 1,
            models: vec![
                entry(&main.provider, &main.model, &["off", "high"]),
                entry("p", "m2", &["low", "high"]),
                entry("p", "m3", &["low"]),
            ],
            default: None,
        }
    }
}

/// Node `resolveSupportedAppThoughtLevel`: a `thoughtLevel` the target model does not offer (the workspace default may
/// come from a previous model) is skipped, with or without an explicit model; the model keeps its own level.
#[tokio::test]
async fn an_unsupported_thought_level_is_skipped() {
    let (_scope, server, kernel) = server();
    let mut without_model = automation_create("s12");
    without_model.as_object_mut().unwrap().remove("model");
    without_model["thoughtLevel"] = json!("max");
    call(&server, "session/create", without_model)
        .await
        .unwrap();
    let mut supported = automation_create("s13");
    supported.as_object_mut().unwrap().remove("model");
    supported["thoughtLevel"] = json!(" high ");
    call(&server, "session/create", supported).await.unwrap();
    // The explicit model `p/m3` offers only `low`: `high` is skipped, the selection's own `low` stays.
    let mut narrow = automation_create("s14");
    narrow["model"]["modelId"] = json!("m3");
    call(&server, "session/create", narrow).await.unwrap();
    let creates: Vec<String> = log(&kernel)
        .into_iter()
        .filter(|line| line.starts_with("create"))
        .collect();
    let main = selection().model;
    assert_eq!(
        creates,
        vec![
            format!("create s12 {main} - edit"),
            format!("create s13 {main} high edit"),
            "create s14 m3 low edit".to_owned(),
        ]
    );
}

/// A `model` that is not an object is refused, never a panic (the handler does not rely on the schema for that).
#[tokio::test]
async fn a_model_that_is_not_an_object_is_refused() {
    let (_scope, server, kernel) = server();
    let mut params = automation_create("s10");
    params["model"] = json!("gpt");
    let error = server
        .dispatch("session/create", params)
        .await
        .map(|reply| reply.result)
        .unwrap_err();
    assert_eq!(error.code, -32602, "{error:?}");
    assert!(log(&kernel).is_empty(), "{:?}", log(&kernel));
}

/// A session whose prepared worktree is not active yet refuses the switches like the v4 route, before the session
/// is opened at the parent checkout.
#[tokio::test]
async fn switches_on_a_session_before_its_worktree_activation_are_refused() {
    let (_scope, server, kernel) = server();
    kernel.stored("s11");
    let marker = crate::worktree::Marker::preparing(&crate::worktree::Request {
        branch_name: "b".to_owned(),
        target_path: "/w/wt".to_owned(),
        base_branch: None,
        attempt_id: None,
    });
    kernel
        .store
        .put_record(&SessionId::new("s11"), &marker.record("s11"))
        .await
        .unwrap();
    for (method, params) in [
        (
            "session/setMode",
            json!({"sessionId": "s11", "mode": "auto"}),
        ),
        (
            "session/setThoughtLevel",
            json!({"sessionId": "s11", "thoughtLevel": "max"}),
        ),
        (
            "session/setModel",
            json!({"sessionId": "s11", "model": {"providerId": "p", "modelId": "m9"}}),
        ),
    ] {
        let error = call(&server, method, params).await.unwrap_err();
        assert!(
            error.message.contains("v4 command session not found: s11"),
            "{method}: {error:?}"
        );
    }
    assert!(log(&kernel).is_empty(), "{:?}", log(&kernel));
    assert!(
        server.bridge.get(&SessionId::new("s11")).is_none(),
        "not opened"
    );
}

/// Node `resolveSupportedAppThoughtLevel` keeps a level only when the model's own list offers it, and a model the
/// registry does not own lists none: a model the directory does not list, or an empty directory, skips the level.
#[tokio::test]
async fn a_thought_level_for_a_model_the_directory_does_not_list_is_skipped() {
    let (_scope, server, kernel) = server();
    let mut unlisted = automation_create("s15");
    unlisted["model"]["modelId"] = json!("m9");
    call(&server, "session/create", unlisted).await.unwrap();
    let (_scope, empty, empty_kernel) = server_without_directory();
    let mut without_model = automation_create("s16");
    without_model.as_object_mut().unwrap().remove("model");
    call(&empty, "session/create", without_model).await.unwrap();
    assert_eq!(log(&kernel)[0], "create s15 m9 low edit");
    assert_eq!(
        log(&empty_kernel)[0],
        format!("create s16 {} - edit", selection().model)
    );
}

/// The session's handle, as the kernel opened it.
fn handle(kernel: &TestKernel, id: &str) -> Arc<TestHandle> {
    kernel.handles.lock().unwrap()[&SessionId::new(id)].clone()
}

/// W9b-1 (9.54): the session's actor reports a running turn (its view and its busy answer).
pub(crate) fn set_session_running(kernel: &TestKernel, id: &str) {
    handle(kernel, id).view.lock().unwrap().running = true;
}

/// W9b-1 (9.54): the session's actor cannot answer (its view and busy answer fail).
pub(crate) fn make_session_blind(kernel: &TestKernel, id: &str) {
    handle(kernel, id)
        .blind
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A request still waiting after a moment: it has not finished while the switch in progress holds the turn.
async fn still_waiting(task: &mut tokio::task::JoinHandle<()>) {
    let finished = tokio::time::timeout(std::time::Duration::from_millis(50), &mut *task).await;
    assert!(
        finished.is_err(),
        "the request finished during another switch"
    );
}

/// Node `runSessionModelConfigMutation`: a session's switches run one at a time, each deciding "unchanged" and reading
/// the model inside its turn, so a concurrent switch can neither be reverted nor make another one look unchanged.
/// The first switch is held inside the actor (its command arrived, not applied) instead of relying on scheduling.
#[tokio::test]
async fn switches_wait_for_the_session_s_switch_in_progress() {
    let (_scope, server, kernel) = server();
    kernel.stored("s17");
    server.live(&SessionId::new("s17")).await.unwrap();
    let (arrival, release) = handle(&kernel, "s17").hold_next();
    let spawn = |method: &'static str, params: Value| {
        let server = server.clone();
        tokio::spawn(async move {
            call(&server, method, params).await.unwrap();
        })
    };
    let first = spawn(
        "session/setModel",
        json!({"sessionId": "s17", "model": {"providerId": "p", "modelId": "m9"}}),
    );
    arrival.await.unwrap();
    let mut thought = spawn(
        "session/setThoughtLevel",
        json!({"sessionId": "s17", "thoughtLevel": "low"}),
    );
    still_waiting(&mut thought).await;
    let mut mode = spawn(
        "session/setMode",
        json!({"sessionId": "s17", "mode": "auto"}),
    );
    still_waiting(&mut mode).await;
    release.send(()).unwrap();
    for task in [first, thought, mode] {
        task.await.unwrap();
    }
    // The thought level applies to the model the first switch chose: it was read inside its own turn, after it.
    assert_eq!(
        log(&kernel),
        vec!["SetModel m9 -", "SetModel m9 low", "SetMode auto"]
    );
}

/// Node runs `applyRequestedSessionConfig` inside the same mutation: a draft's config applied at its activation takes
/// the switch turn too, so a concurrent `setModel` is applied after it and is the one the session keeps.
#[tokio::test]
async fn a_draft_s_config_takes_the_switch_turn() {
    let (_scope, server, kernel) = server();
    kernel.stored("s19");
    let live = server.live(&SessionId::new("s19")).await.unwrap();
    let (arrival, release) = handle(&kernel, "s19").hold_next();
    let draft = {
        let server = server.clone();
        tokio::spawn(async move {
            let envelope = super::envelope(
                "activateSubmissionReservation",
                "c-draft".to_owned(),
                Some(&SessionId::new("s19")),
                Value::Null,
            );
            let config: crate::commands::SessionConfig = serde_json::from_value(
                json!({"modelSelection": {"providerId": "p", "modelId": "m9"}}),
            )
            .unwrap();
            crate::commands::apply_draft_config(
                &server,
                &live,
                &envelope,
                &config,
                &Default::default(),
            )
            .await
            .unwrap();
        })
    };
    arrival.await.unwrap();
    let mut switch = {
        let server = server.clone();
        tokio::spawn(async move {
            call(
                &server,
                "session/setModel",
                json!({"sessionId": "s19", "model": {"providerId": "p", "modelId": "m7"}}),
            )
            .await
            .unwrap();
        })
    };
    still_waiting(&mut switch).await;
    release.send(()).unwrap();
    draft.await.unwrap();
    switch.await.unwrap();
    assert_eq!(log(&kernel), vec!["SetModel m9 -", "SetModel m7 -"]);
}

/// Node `setThoughtLevel`: the schema allows the level to be absent (`nonEmptyString.optional()`) and the handler then
/// refuses it (`thoughtLevel is required`) before the session is read; an empty level is the schema's refusal.
#[tokio::test]
async fn a_missing_thought_level_is_refused() {
    let (_scope, server, kernel) = server();
    kernel.stored("s20");
    let error = call(
        &server,
        "session/setThoughtLevel",
        json!({"sessionId": "s20"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (-32602, "thoughtLevel is required")
    );
    let error = call(
        &server,
        "session/setThoughtLevel",
        json!({"sessionId": "s20", "thoughtLevel": ""}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, -32602, "{}", error.message);
    assert!(log(&kernel).is_empty(), "{:?}", log(&kernel));
}

/// When the actor cannot answer, the switches compare against the projection (`held_config`'s fallback).
#[tokio::test]
async fn a_switch_without_the_session_s_view_compares_against_the_projection() {
    let (_scope, server, kernel) = server();
    kernel.stored("s18");
    call(
        &server,
        "session/setMode",
        json!({"sessionId": "s18", "mode": "auto"}),
    )
    .await
    .unwrap();
    let handle = kernel.handles.lock().unwrap()[&SessionId::new("s18")].clone();
    handle
        .blind
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // The projection has not seen `auto` (no event arrived) and still shows `build`: a switch to `build` is unchanged,
    // one to `auto` is sent again. The snapshot answered after the switch needs the actor too, so both answers are
    // that read's error (a refused switch would answer its own); what the switch decided is in the kernel's log.
    for mode in ["build", "auto"] {
        let error = call(
            &server,
            "session/setMode",
            json!({"sessionId": "s18", "mode": mode}),
        )
        .await
        .unwrap_err();
        assert!(
            error.message.contains("the session actor stopped"),
            "{}",
            error.message
        );
    }
    assert_eq!(log(&kernel), vec!["SetMode auto", "SetMode auto"]);
}

/// The warnings of the current thread, each as field name → value (`Debug` text).
#[derive(Clone, Default)]
struct Warnings(Arc<StdMutex<Vec<std::collections::BTreeMap<&'static str, String>>>>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut fields = std::collections::BTreeMap::new();
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                fields.insert(field.name(), format!("{value:?}"));
            },
        );
        self.0.lock().unwrap().push(fields);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// A model without a provider and model id (the schema refuses it; the handler does not rely on that) leaves no model
/// to check a `thoughtLevel` against: the level is skipped and the skip is logged.
#[tokio::test]
async fn a_thought_level_for_an_unparseable_model_is_skipped_and_logged() {
    // A second registered dispatcher keeps tracing-core from caching a callsite's interest from whichever thread
    // registered it first (a parallel test without this subscriber would cache "never").
    let _second = tracing::Dispatch::new(Warnings::default());
    let warnings = Warnings::default();
    let _guard = tracing::subscriber::set_default(warnings.clone());
    let (_scope, server, _kernel) = server();
    let mut params = automation_create("s21");
    params["model"] = json!({"name": "m2"});
    let created = server.dispatch("session/create", params).await;
    assert!(created.is_ok(), "{:?}", created.err());
    let skipped: Vec<_> = warnings
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|fields| {
            fields.get("event").map(String::as_str)
                == Some("\"zcode_protocol.session_create.thought_level_skipped\"")
        })
        .cloned()
        .collect();
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(
        skipped[0].get("level").map(String::as_str),
        Some("\"high\"")
    );
}

fn claude_import(id: &str) -> Value {
    let mut params = automation_create(id);
    params["importedHistory"] = json!({
        "source": "claudeCode",
        "title": "Imported chat",
        "createdAt": 1000,
        "updatedAt": 2000,
        "messages": [
            {"role": "user", "content": "hello", "timestamp": 1000},
            {"role": "assistant", "content": "hi"},
        ],
    });
    params
}

/// Node `persistImportedSessionHistory` then `app.resume()`: the history is stored (that persists the draft, whatever
/// the persistence), then the runtime is opened again so it loads the history. Nothing persists the session twice.
#[tokio::test]
async fn a_claude_code_import_stores_the_history_and_opens_the_session_again() {
    let (_scope, server, kernel) = server();
    call(&server, "session/create", claude_import("s9"))
        .await
        .unwrap();
    assert_eq!(
        log(&kernel),
        vec![
            "create s9 m2 high edit".to_owned(),
            "import s9 Some(\"Imported chat\") Some(1000) Some(2000) u:hello:Some(1000),a:hi:None"
                .to_owned(),
            "close s9".to_owned(),
            "DisableTitleGeneration".to_owned(),
        ]
    );
    assert!(server.bridge.get(&SessionId::new("s9")).is_some());
}

/// An import that fails leaves no half-created id behind (the Host's retry with the same id is not refused).
#[tokio::test]
async fn a_failed_import_leaves_no_session_behind() {
    let (_scope, server, kernel) = server();
    kernel
        .fail_import
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = call(&server, "session/create", claude_import("s9"))
        .await
        .unwrap_err();
    assert!(!error.message.contains("disk full"), "{error:?}");
    assert!(error.message.contains("import"), "{error:?}");
    let log = log(&kernel);
    assert_eq!(log[0], "create s9 m2 high edit");
    assert!(log.contains(&"discard s9".to_owned()), "{log:?}");
    assert!(log.contains(&"close s9".to_owned()), "{log:?}");
    assert!(server.bridge.get(&SessionId::new("s9")).is_none());
}

/// The golden Node wrote (`parsed` is what `zcodeSessionImportHistorySchema` made of `raw`).
fn shared_golden() -> Value {
    serde_json::from_str(include_str!(
        "../../../node-store/src/fixtures/shared_context_golden.json"
    ))
    .unwrap()
}

/// The params of a `sharedContext` import become the schema's output: trimmed strings, the schema's key order, the
/// provenance without the keys the input left out.
#[test]
fn a_shared_context_import_parses_like_the_node_schema() {
    let golden = shared_golden();
    for (raw, parsed) in [
        (&golden["raw"], &golden["history"]),
        (&golden["minimal"]["raw"], &golden["minimal"]["parsed"]),
    ] {
        let import = super::shared_context_import(raw).unwrap();
        assert_eq!(import.title, parsed["title"].as_str().unwrap());
        assert_eq!(import.created_at, parsed["createdAt"].as_u64());
        assert_eq!(import.markdown, parsed["markdown"].as_str().unwrap());
        assert_eq!(
            Value::Object(import.provenance).to_string(),
            parsed["provenance"].to_string()
        );
    }
}

/// A string the schema trims to nothing is refused like the schema's `min(1)`.
#[test]
fn a_blank_shared_context_title_is_refused() {
    let mut raw = shared_golden()["raw"].clone();
    raw["title"] = json!("   ");
    let error = super::shared_context_import(&raw).unwrap_err();
    assert_eq!(error.code, -32602);
    let mut raw = shared_golden()["raw"].clone();
    raw["provenance"]["shareId"] = json!(" ");
    assert!(super::shared_context_import(&raw).is_err());
}

/// The `sharedContext` import reaches the store's shared context port, not the history one.
#[tokio::test]
async fn a_shared_context_import_is_stored_through_its_own_port() {
    let golden = shared_golden();
    let import = super::shared_context_import(&golden["raw"]).unwrap();
    let log: Log = Arc::new(StdMutex::new(Vec::new()));
    let queries = Queries {
        store: Arc::new(MemoryStore::default()),
        log: log.clone(),
        fail_persist: false,
        fail_import: false,
    };
    super::Imported::SharedContext(import)
        .store(&queries, &SessionId::new("s1"))
        .await
        .unwrap();
    let entries = log.lock().unwrap().clone();
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].starts_with("import-shared s1 \"Shared chat\" Some(1000)"),
        "{entries:?}"
    );
}

fn shared_import(id: &str) -> Value {
    let mut params = automation_create(id);
    params["importedHistory"] = shared_golden()["raw"].clone();
    params
}

/// Node `persistImportedSessionHistory` for a `sharedContext` import, then `app.resume()`: the share is stored in one
/// call of the store's own port (which persists the draft), then the session is opened again, like the Claude Code
/// import. Nothing persists the session twice.
#[tokio::test]
async fn a_shared_context_import_stores_the_share_and_opens_the_session_again() {
    let (_scope, server, kernel) = server();
    call(&server, "session/create", shared_import("s8"))
        .await
        .unwrap();
    let log = log(&kernel);
    assert_eq!(log[0], "create s8 m2 high edit");
    assert!(
        log[1].starts_with(
            "import-shared s8 \"Shared chat\" Some(1000) \"# Shared\\n\\nsome context\" "
        ),
        "{log:?}"
    );
    assert_eq!(&log[2..], ["close s8", "DisableTitleGeneration"]);
    assert!(server.bridge.get(&SessionId::new("s8")).is_some());
}

/// A failed share import leaves no half-created id behind either.
#[tokio::test]
async fn a_failed_shared_context_import_leaves_no_session_behind() {
    let (_scope, server, kernel) = server();
    kernel
        .fail_import
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = call(&server, "session/create", shared_import("s8"))
        .await
        .unwrap_err();
    assert!(!error.message.contains("disk full"), "{error:?}");
    let log = log(&kernel);
    assert!(log.contains(&"discard s8".to_owned()), "{log:?}");
    assert!(server.bridge.get(&SessionId::new("s8")).is_none());
}

/// The Host's params are checked like the schema: a share whose title is blank is `-32602`, before anything is created.
#[tokio::test]
async fn a_blank_shared_context_title_is_refused_before_the_kernel() {
    let (_scope, server, kernel) = server();
    let mut params = shared_import("s8");
    params["importedHistory"]["title"] = json!("  ");
    let error = call(&server, "session/create", params).await.unwrap_err();
    assert_eq!(error.code, -32602);
    assert!(log(&kernel).is_empty(), "{:?}", log(&kernel));
}
