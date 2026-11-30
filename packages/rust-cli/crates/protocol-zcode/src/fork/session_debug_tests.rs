//! `session/debug` (specs/fork-rust-session-debug.md): the main session's record, fed through the session's event
//! sink the way the pump does, and read through the method. The goldens are written by Node's own code
//! (`scripts/rust-cli/session-debug-goldens.ts`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use rust_cli_base::TaskScope;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{CommandId, EnvironmentId, MessageId, SessionId, TraceId, TurnId};
use rust_cli_kernel_api::message::Usage;
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{ModelError, ModelNotice, ModelSelection, QuerySource};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::session_api::{
    Ack, CommandEnvelope, CreateSession, EndReason, Kernel, KernelError, KernelEvent,
    SequencedEvent, SessionHandle, SessionView,
};
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::store::{
    SessionFilter, SessionKind, SessionMeta, SessionSummary, StoreQueries,
};
use rust_cli_kernel_api::testing::{FixedClock, HandleOverride, MemoryStore, selection};
use rust_cli_protocol_core::connection::{self, Options, Service};
use rust_cli_protocol_core::rpc::RpcError;
use rust_cli_protocol_core::sessions::SessionSink;
use serde_json::{Value, json};

use crate::context::Context;
use crate::server::{Defaults, Handler, SESSION_UNAVAILABLE, Server};

const OPEN: &str = "open";
const COLD: &str = "cold";
const CHILD: &str = "sess_subagent_1";
const GOLDEN: &str = include_str!("../../tests/golden/session-debug.json");

struct TestHandle {
    id: SessionId,
    view: SessionView,
}

#[async_trait]
impl HandleOverride for TestHandle {
    fn id(&self) -> &SessionId {
        &self.id
    }

    async fn send(&self, _envelope: CommandEnvelope) -> Ack {
        Ack::Duplicate
    }

    fn subscribe(&self, _after: Option<u64>) -> BoxStream<'static, SequencedEvent> {
        stream::empty().boxed()
    }

    async fn view(&self) -> Result<SessionView, KernelError> {
        Ok(self.view.clone())
    }

    async fn close(&self, _reason: EndReason) -> Vec<String> {
        Vec::new()
    }
}

struct TestKernel {
    handles: HashMap<String, Arc<TestHandle>>,
    opened: StdMutex<Vec<String>>,
}

#[async_trait]
impl Kernel for TestKernel {
    fn queries(&self) -> Arc<dyn StoreQueries> {
        Arc::new(MemoryStore::default())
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
        self.opened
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

    async fn list_sessions(
        &self,
        _filter: SessionFilter,
    ) -> Result<Vec<SessionSummary>, KernelError> {
        Ok(Vec::new())
    }
}

fn handle(id: &str) -> Arc<TestHandle> {
    let meta = SessionMeta {
        id: SessionId::new(id),
        kind: SessionKind::Interactive,
        parent: None,
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/w"),
        },
        title: String::new(),
        trace: TraceId::new("trace"),
        created_at_ms: 1000,
        incognito: None,
    };
    Arc::new(TestHandle {
        id: SessionId::new(id),
        view: SessionView::new(meta, Vec::new(), selection(), PermissionMode::Default),
    })
}

struct Fixture {
    _scope: TaskScope,
    handler: Handler,
    server: Arc<Server>,
    kernel: Arc<TestKernel>,
}

/// `OPEN` is open; `COLD` exists in the kernel but was never opened.
async fn fixture() -> Fixture {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    let kernel = Arc::new(TestKernel {
        handles: HashMap::from([
            (OPEN.to_owned(), handle(OPEN)),
            (COLD.to_owned(), handle(COLD)),
            (CHILD.to_owned(), handle(CHILD)),
        ]),
        opened: StdMutex::new(Vec::new()),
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
    server.live(&SessionId::new(OPEN)).await.unwrap();
    Fixture {
        _scope: scope,
        handler: Handler(server.clone()),
        server,
        kernel,
    }
}

async fn debug(fixture: &Fixture, params: Value) -> Result<Value, RpcError> {
    fixture
        .handler
        .request("session/debug", params)
        .await
        .map(|reply| reply.result)
}

/// Every number as an `f64`: Node writes `40`, serde_json reads an integer, Rust computes `40.0`.
fn numbers_as_floats(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64().unwrap()),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_floats).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, item)| (key.clone(), numbers_as_floats(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn source_of(name: &str) -> QuerySource {
    match name {
        "main_turn" => QuerySource::MainThread,
        "subagent" => QuerySource::Subagent("agent_1".to_owned()),
        "compact" => QuerySource::Compact,
        "session_title" => QuerySource::Side(SideSource::SessionTitle),
        other => panic!("golden source {other}"),
    }
}

/// The `ModelCall` of one golden request.
fn call_of(item: &Value) -> ModelCall {
    let started = item["startedAtMs"].as_u64().unwrap();
    let mut call = ModelCall::new(
        MessageId::new(item["requestId"].as_str().unwrap()),
        source_of(item["source"].as_str().unwrap()),
        ModelSelection::new(
            item["providerId"].as_str().unwrap().to_owned(),
            item["modelId"].as_str().unwrap().to_owned(),
        ),
        started,
        item["completedAtMs"].as_u64().unwrap(),
        CallStatus::Completed,
    );
    call.first_content_at_ms = item["firstContentAtMs"].as_u64();
    call.retries = u32::try_from(item["retries"].as_u64().unwrap()).unwrap();
    call.usage = item["usage"].as_object().map(|usage| Usage {
        input_tokens: usage["input"].as_u64().unwrap(),
        output_tokens: usage["output"].as_u64().unwrap(),
        cache_creation_input_tokens: usage["cacheWrite"].as_u64().unwrap(),
        cache_read_input_tokens: usage["cacheRead"].as_u64().unwrap(),
    });
    call
}

async fn send(fixture: &Fixture, session: &str, seq: u64, event: KernelEvent) {
    let live = fixture.server.live(&SessionId::new(session)).await.unwrap();
    live.sink
        .event(SequencedEvent {
            seq,
            event,
            revision: 0,
        })
        .await;
}

/// The error a golden retry message reads as (its text is the error's `Display`).
fn error_of(message: &str) -> ModelError {
    if let Some(text) = message.strip_prefix("rate limited: ") {
        return ModelError::RateLimited {
            message: text.to_owned(),
            retry_after_ms: None,
        };
    }
    if let Some(text) = message.strip_prefix("server error 503: ") {
        return ModelError::Server {
            status: 503,
            message: text.to_owned(),
        };
    }
    let text = message
        .strip_prefix("network error: ")
        .expect("golden error");
    ModelError::Network {
        message: text.to_owned(),
    }
}

/// The `ModelNotice` of a golden notice step.
fn notice_of(kind: &str, item: &Value) -> ModelNotice {
    match kind {
        "retrying" => ModelNotice::Retrying {
            attempt: u32::try_from(item["attempt"].as_u64().unwrap()).unwrap(),
            max_retries: 5,
            delay_ms: item["delayMs"].as_u64().unwrap(),
            error: error_of(item["message"].as_str().unwrap()),
        },
        "stalled" => ModelNotice::Stalled { retry_in_ms: 3_000 },
        other => panic!("golden notice {other}"),
    }
}

/// Node's own snapshot of each scenario, replayed through the session's event sink: the turn is opened with the
/// golden's trace and query ids (the pump learns them from the turn's events), then each request completes.
#[tokio::test]
async fn the_snapshot_of_each_scenario_is_the_one_node_builds() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let scenarios = golden["main"].as_array().unwrap();
    assert!(scenarios.len() >= 10);
    for scenario in scenarios {
        let fixture = fixture().await;
        let calls = scenario["calls"].as_array().unwrap();
        let mut trace = String::new();
        let mut seq = 0;
        for item in calls {
            let wanted = item["traceId"].as_str().unwrap();
            if wanted != trace {
                trace = wanted.to_owned();
                let command = calls
                    .iter()
                    .find(|other| other["traceId"] == wanted && other["queryId"].is_string())
                    .and_then(|other| other["queryId"].as_str())
                    .map(CommandId::new);
                seq += 1;
                send(
                    &fixture,
                    OPEN,
                    seq,
                    KernelEvent::TurnStarted {
                        turn: TurnId::new(wanted),
                        command,
                    },
                )
                .await;
            }
            seq += 1;
            let event = match item["notice"].as_str() {
                Some(kind) => KernelEvent::ModelNotice {
                    notice: notice_of(kind, item),
                },
                None => KernelEvent::ModelRequestCompleted {
                    call: Box::new(call_of(item)),
                },
            };
            send(&fixture, OPEN, seq, event).await;
        }
        let expected = numbers_as_floats(&scenario["snapshot"]);
        let mut actual =
            numbers_as_floats(&debug(&fixture, json!({"sessionId": OPEN})).await.unwrap());
        // The golden's session id is Node's fixture id.
        actual["sessionId"] = expected["sessionId"].clone();
        assert_eq!(actual, expected, "{}", scenario["name"]);
    }
}

#[tokio::test]
async fn an_open_session_without_a_request_answers_an_empty_snapshot() {
    let fixture = fixture().await;
    assert_eq!(
        debug(&fixture, json!({"sessionId": OPEN})).await.unwrap(),
        json!({"sessionId": OPEN, "rounds": [], "networkEntries": [], "cache": null})
    );
}

/// Node `requireSession`: a session that is not active is `sessionUnavailable`. The method never opens a stored session:
/// the Developer Tools pane polls it every second.
#[tokio::test]
async fn a_session_that_is_not_open_is_unavailable_and_is_not_opened() {
    let fixture = fixture().await;
    for id in [COLD, "unknown"] {
        let error = debug(&fixture, json!({"sessionId": id})).await.unwrap_err();
        assert_eq!(error.code, SESSION_UNAVAILABLE, "{id}");
    }
    assert_eq!(*fixture.kernel.opened.lock_unpoisoned(), vec![OPEN]);
}

/// `sessionDebugParamsSchema` is strict: `{sessionId: string(min 1)}`.
#[tokio::test]
async fn the_params_are_strict() {
    let fixture = fixture().await;
    for params in [
        json!({}),
        json!({"sessionId": ""}),
        json!({"sessionId": 7}),
        json!({"sessionId": OPEN, "extra": true}),
        json!(null),
    ] {
        let error = debug(&fixture, params.clone()).await.unwrap_err();
        assert_eq!(error.code, -32602, "{params}");
    }
}

/// The record belongs to the open session: a session that is closed and opened again starts with none.
#[tokio::test]
async fn the_record_goes_with_the_session() {
    let fixture = fixture().await;
    let item = json!({
        "requestId": "req_1", "source": "main_turn", "startedAtMs": 1000, "firstContentAtMs": 3000,
        "completedAtMs": 6000, "retries": 0, "usage": {"input": 1, "output": 2, "cacheRead": 3, "cacheWrite": 4},
        "providerId": "p", "modelId": "m", "traceId": "turn_1", "queryId": null,
    });
    send(
        &fixture,
        OPEN,
        1,
        KernelEvent::ModelRequestCompleted {
            call: Box::new(call_of(&item)),
        },
    )
    .await;
    let snapshot = debug(&fixture, json!({"sessionId": OPEN})).await.unwrap();
    assert_eq!(snapshot["rounds"].as_array().unwrap().len(), 1);
    fixture.server.bridge.close(&SessionId::new(OPEN));
    let error = debug(&fixture, json!({"sessionId": OPEN}))
        .await
        .unwrap_err();
    assert_eq!(error.code, SESSION_UNAVAILABLE);
    fixture.server.live(&SessionId::new(OPEN)).await.unwrap();
    assert_eq!(
        debug(&fixture, json!({"sessionId": OPEN})).await.unwrap()["rounds"],
        json!([])
    );
}

/// A child's record is read from the FIFO whether or not its own pane has a `Live` open: that `Live` has no record, so
/// it falls through to the FIFO and is not answered empty. A child that was never observed and has no `Live` is unavailable.
#[tokio::test]
async fn a_child_is_read_from_the_fifo_with_or_without_its_pane() {
    let fixture = fixture().await;
    let item = json!({
        "requestId": "child_req", "source": "subagent", "startedAtMs": 1000, "firstContentAtMs": 3000,
        "completedAtMs": 6000, "retries": 0, "usage": {"input": 1, "output": 2, "cacheRead": 3, "cacheWrite": 4},
        "providerId": "p", "modelId": "m", "traceId": "turn_c", "queryId": null,
    });
    let error = debug(&fixture, json!({"sessionId": CHILD}))
        .await
        .unwrap_err();
    assert_eq!(error.code, SESSION_UNAVAILABLE);
    fixture
        .server
        .context
        .child_debug
        .observe(CHILD, &call_of(&item), "turn_c");
    let without_pane = debug(&fixture, json!({"sessionId": CHILD})).await.unwrap();
    assert_eq!(without_pane["networkEntries"][0]["requestId"], "child_req");
    fixture.server.live(&SessionId::new(CHILD)).await.unwrap();
    let with_pane = debug(&fixture, json!({"sessionId": CHILD})).await.unwrap();
    assert_eq!(with_pane, without_pane);
}
