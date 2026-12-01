//! Workspace model calls (specs/fork-rust-workspace-model-calls-offpeak.md): the workspace ref the requester session
//! carries, and the `model_usage` row of `workspace/generateText` that goes to the open session of the workspace.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_base::TaskScope;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::ids::{EnvironmentId, SessionId};
use rust_cli_kernel_api::message::{StopReason, Usage};
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{BlockDelta, ModelError, ModelEvent, QuerySource};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::provider::{
    CatalogModel, ModelCapabilities, ModelCatalog, ModelDirectory, WireProtocol,
};
use rust_cli_kernel_api::session_api::{CreateSession, Kernel, KernelError, SessionHandle};
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::store::{SessionFilter, SessionSummary, StoreQueries};
use rust_cli_kernel_api::testing::{FixedClock, MemoryStore, ScriptedModel, selection};
use rust_cli_protocol_core::connection::{self, Options};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::*;
use crate::context::Context;
use crate::server::{Defaults, Server};

/// A kernel that opens nothing and keeps the usage rows it is asked to store.
struct RowKernel {
    store: Arc<MemoryStore>,
    rows: Mutex<Vec<(SessionId, ModelCall)>>,
    /// The store refuses the row, as a full disk would.
    refuse: bool,
}

#[async_trait]
impl Kernel for RowKernel {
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
        _session: &SessionId,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        Err(KernelError::Unsupported {
            what: "open".to_owned(),
        })
    }

    async fn list_sessions(
        &self,
        _filter: SessionFilter,
    ) -> Result<Vec<SessionSummary>, KernelError> {
        Ok(Vec::new())
    }

    async fn delete_session(&self, _session: &SessionId) -> Result<(), KernelError> {
        Ok(())
    }

    async fn record_side_model_call(
        &self,
        session: &SessionId,
        call: ModelCall,
    ) -> Result<(), KernelError> {
        if self.refuse {
            return Err(KernelError::Failed {
                message: "database or disk is full".to_owned(),
            });
        }
        self.rows.lock_unpoisoned().push((session.clone(), call));
        Ok(())
    }
}

struct Directory;

#[async_trait]
impl ModelDirectory for Directory {
    async fn catalog(&self) -> ModelCatalog {
        ModelCatalog {
            revision: 1,
            models: vec![CatalogModel {
                provider: "p".to_owned(),
                provider_name: "p".to_owned(),
                model: "small".to_owned(),
                protocol: WireProtocol::OpenAiChatCompletions,
                reasoning_levels: Vec::new(),
                default_reasoning_level: None,
                context_window: 200_000,
                max_output_tokens: 256,
                capabilities: ModelCapabilities::default(),
                connection: None,
                host: None,
            }],
            default: None,
        }
    }
}

fn start(model: Arc<ScriptedModel>, refuse: bool) -> (TaskScope, Arc<Server>, Arc<RowKernel>) {
    let scope = TaskScope::root("test", |_| {});
    let (out, _reader) = tokio::io::duplex(1 << 16);
    let (peer, _writer) = connection::start(out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(5))));
    context.set_models(Arc::new(Directory));
    context.set_model_port(model);
    let kernel = Arc::new(RowKernel {
        store: Arc::new(MemoryStore::default()),
        rows: Mutex::new(Vec::new()),
        refuse,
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
    (scope, server, kernel)
}

fn finished(text: &str) -> Vec<Result<ModelEvent, ModelError>> {
    vec![
        Ok(ModelEvent::MessageStart {
            id: "m".to_owned(),
            model: "small".to_owned(),
            usage: Usage {
                input_tokens: 7,
                ..Usage::default()
            },
        }),
        Ok(ModelEvent::BlockStart {
            index: 0,
            block: rust_cli_kernel_api::message::ContentBlock::Text {
                text: String::new(),
            },
        }),
        Ok(ModelEvent::BlockDelta {
            index: 0,
            delta: BlockDelta::Text(text.to_owned()),
        }),
        Ok(ModelEvent::BlockStop { index: 0 }),
        Ok(ModelEvent::MessageDelta {
            stop_reason: Some(StopReason::EndTurn),
            usage: Usage {
                input_tokens: 7,
                output_tokens: 3,
                ..Usage::default()
            },
        }),
        Ok(ModelEvent::MessageStop),
    ]
}

fn params(workspace: Value, source: &str) -> Value {
    json!({"workspace": workspace, "selection": {"providerId": "p", "modelId": "small"},
        "prompt": "p", "querySource": source})
}

fn local() -> Value {
    json!({"workspacePath": "/w", "workspaceKey": "/w"})
}

fn remote() -> Value {
    json!({"workspacePath": "/srv/w", "workspaceIdentity": "remote:ssh:h:22:u:/srv/w",
        "remoteSessionId": "r1", "workspaceKey": "remote:ssh:h:22:u:/srv/w"})
}

#[tokio::test]
async fn an_open_session_of_the_workspace_gets_one_row() {
    let model = Arc::new(ScriptedModel::new(vec![finished("fix: a")]));
    let (_scope, server, kernel) = start(model, false);
    server.context.register("s1", "/w");

    let result = generate_text(&server, &params(local(), "git_commit_message"))
        .await
        .unwrap();
    assert_eq!(result["text"], "fix: a");

    let rows = kernel.rows.lock_unpoisoned();
    assert_eq!(rows.len(), 1);
    let (session, call) = &rows[0];
    assert_eq!(session.as_str(), "s1");
    assert_eq!(call.source, QuerySource::Side(SideSource::GitCommitMessage));
    assert_eq!(call.source.node_name(), "git_commit_message");
    assert_eq!(call.status, CallStatus::Completed);
    assert_eq!(call.selection.model, "small");
    assert_eq!(call.stop_reason, Some(StopReason::EndTurn));
    let usage = call.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));
    assert!(call.first_token_at_ms.is_some());
    assert!(call.error.is_none());
}

#[tokio::test]
async fn another_source_is_stored_as_workspace_generate_text() {
    let model = Arc::new(ScriptedModel::new(vec![finished("x")]));
    let (_scope, server, kernel) = start(model, false);
    server.context.register("s1", "/w");
    generate_text(&server, &params(local(), "test_sidecar_page"))
        .await
        .unwrap();
    let rows = kernel.rows.lock_unpoisoned();
    assert_eq!(rows[0].1.source.node_name(), "workspace_generate_text");
}

/// The key is `workspaceIdentity?.trim() || workspacePath`: a remote workspace matches the session listed under its
/// identity, never a local session that happens to share the path.
#[tokio::test]
async fn the_row_goes_to_the_session_of_the_identity_key() {
    let model = Arc::new(ScriptedModel::new(vec![finished("x")]));
    let (_scope, server, kernel) = start(model, false);
    server.context.register("local-s", "/srv/w");
    server
        .context
        .register("remote-s", "remote:ssh:h:22:u:/srv/w");
    generate_text(&server, &params(remote(), "git_commit_message"))
        .await
        .unwrap();
    let rows = kernel.rows.lock_unpoisoned();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.as_str(), "remote-s");
}

/// Node's insert fails the `session(id)` foreign key without an open session, and a Rust write would store a draft.
#[tokio::test]
async fn no_open_session_and_a_draft_store_no_row() {
    let model = Arc::new(ScriptedModel::new(vec![finished("a"), finished("b")]));
    let (_scope, server, kernel) = start(model, false);

    generate_text(&server, &params(local(), "git_commit_message"))
        .await
        .unwrap();
    assert!(kernel.rows.lock_unpoisoned().is_empty());

    server.context.register("s1", "/w");
    kernel.store.mark_draft(&SessionId::new("s1"));
    generate_text(&server, &params(local(), "git_commit_message"))
        .await
        .unwrap();
    assert!(kernel.rows.lock_unpoisoned().is_empty());
}

#[tokio::test]
async fn the_connectivity_probe_stores_no_row() {
    let model = Arc::new(ScriptedModel::new(vec![finished("ok")]));
    let (_scope, server, kernel) = start(model, false);
    server.context.register("s1", "/w");
    let probe = json!({"workspace": local(), "selection": {"providerId": "p", "modelId": "small"}});
    test_connectivity(&server, &probe).await.unwrap();
    assert!(kernel.rows.lock_unpoisoned().is_empty());
}

#[tokio::test]
async fn a_failed_call_stores_an_error_row() {
    let model = Arc::new(ScriptedModel::new(vec![vec![Err(ModelError::Network {
        message: "reset".to_owned(),
    })]]));
    let (_scope, server, kernel) = start(model, false);
    server.context.register("s1", "/w");
    let error = generate_text(&server, &params(local(), "git_commit_message"))
        .await
        .unwrap_err();
    assert_eq!(error.code, -32603);
    let rows = kernel.rows.lock_unpoisoned();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.status, CallStatus::Error);
    assert!(matches!(rows[0].1.error, Some(ModelError::Network { .. })));
}

/// Node's `.catch` records `error` for an abort too, so `cancelled_by_user` stays 0.
#[tokio::test]
async fn a_cancelled_call_stores_an_error_row() {
    let gate = Arc::new(Notify::new());
    let model = Arc::new(ScriptedModel::new(vec![finished("never")]).gated(gate));
    let (_scope, server, kernel) = start(model.clone(), false);
    server.context.register("s1", "/w");
    let mut request = params(local(), "git_commit_message");
    request["operationId"] = json!("op-1");
    let running = tokio::spawn({
        let server = server.clone();
        async move { generate_text(&server, &request).await }
    });
    while model.requests().is_empty() {
        tokio::task::yield_now().await;
    }
    cancel(&server, &json!({"operationId": "op-1"})).unwrap();
    let error = running.await.unwrap().unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "model_request_cancelled");
    let rows = kernel.rows.lock_unpoisoned();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.status, CallStatus::Error);
    assert!(matches!(rows[0].1.error, Some(ModelError::Cancelled)));
}

/// Usage is an observation: a store that refuses the row does not change the call's answer.
#[tokio::test]
async fn a_refused_row_does_not_fail_the_call() {
    let model = Arc::new(ScriptedModel::new(vec![finished("kept")]));
    let (_scope, server, kernel) = start(model, true);
    server.context.register("s1", "/w");
    let result = generate_text(&server, &params(local(), "git_commit_message"))
        .await
        .unwrap();
    assert_eq!(result["text"], "kept");
    assert!(kernel.rows.lock_unpoisoned().is_empty());
}

/// The credential request names the workspace as the Host sent it, `workspaceIdentity` and `remoteSessionId` included,
/// for both methods; the requester is not an open session.
#[tokio::test]
async fn the_requester_carries_the_whole_workspace_ref() {
    for probe in [false, true] {
        let gate = Arc::new(Notify::new());
        let model = Arc::new(ScriptedModel::new(vec![finished("ok")]).gated(gate.clone()));
        let (_scope, server, _kernel) = start(model.clone(), false);
        let call = if probe {
            json!({"workspace": remote(), "selection": {"providerId": "p", "modelId": "small"}})
        } else {
            params(remote(), "git_commit_message")
        };
        let running = tokio::spawn({
            let server = server.clone();
            async move {
                if probe {
                    test_connectivity(&server, &call).await
                } else {
                    generate_text(&server, &call).await
                }
            }
        });
        let session = loop {
            if let Some(request) = model.requests().first() {
                break request.options.session_id.clone().unwrap();
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(
            server.context.workspace_ref(session.as_str()),
            Some(remote())
        );
        assert_eq!(
            server.context.workspace_of(session.as_str()).as_deref(),
            Some("/srv/w")
        );
        assert_eq!(
            server.context.open_session_in("remote:ssh:h:22:u:/srv/w"),
            None
        );
        gate.notify_one();
        running.await.unwrap().unwrap();
        assert_eq!(server.context.workspace_ref(session.as_str()), None);
    }
}

/// A missing `workspaceKey` is derived (`workspaceIdentity?.trim() || workspacePath`), a blank identity is dropped.
#[test]
fn the_workspace_ref_is_normalized() {
    let (reference, key) =
        workspace_ref(&json!({"workspace": {"workspacePath": "/w", "workspaceIdentity": "  "}}))
            .unwrap();
    assert_eq!(
        reference,
        json!({"workspacePath": "/w", "workspaceKey": "/w"})
    );
    assert_eq!(key, "/w");

    let (reference, key) = workspace_ref(&json!({"workspace": {"workspacePath": "/srv/w",
        "workspaceIdentity": " remote:docker:c:/srv/w ", "remoteSessionId": "r"}}))
    .unwrap();
    assert_eq!(
        reference,
        json!({"workspacePath": "/srv/w", "workspaceIdentity": "remote:docker:c:/srv/w",
            "remoteSessionId": "r", "workspaceKey": "remote:docker:c:/srv/w"})
    );
    assert_eq!(key, "remote:docker:c:/srv/w");
}
