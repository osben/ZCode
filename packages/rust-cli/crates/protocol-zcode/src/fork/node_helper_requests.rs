//! Fork: the helper's requests to Rust (specs/fork-rust-node-helper.md F3, "Helper → Rust requests":
//! `helper/authorizeAppTool` and `helper/sampleModel`). Each carries a
//! `requestKey`; `helper/cancelRequest {requestKey}` abandons one, and Rust drops its work for that key (a pending
//! prompt is withdrawn). A cancel can overtake its request (`serve` runs each in its own task), so a key cancelled
//! before its request began is remembered (a bounded tombstone list) and the request starts cancelled. A helper that
//! exits abandons all of its generation's requests.

use std::collections::{HashMap, VecDeque};
use std::sync::Weak;

use async_trait::async_trait;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_protocol_core::rpc::RpcError;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{NodeHelper, unavailable};

pub(crate) const AUTHORIZE_APP_TOOL: &str = "helper/authorizeAppTool";
pub(crate) const SAMPLE_MODEL: &str = "helper/sampleModel";
/// F3b(c) PR 2: a helper-hosted server's `elicitation/create`, relayed to the session's user (`{requestKey, sessionId,
/// turnId?, toolUseId, serverName, message, requestedSchema?}`).
pub(crate) const ELICITATION: &str = "helper/elicitation";
/// F4b: the browser broker's Host requests, relayed to Main after an owned-session check (F4-D5).
pub(crate) const BROWSER_LIST: &str = "interaction/browserList";
pub(crate) const BROWSER_EXECUTE: &str = "interaction/browserExecute";
/// Official-auth plugins (specs/fork-rust-official-auth-plugins.md): the helper's identity-header request, relayed to
/// the Host after the params and the workspace are checked.
pub(crate) const OFFICIAL_AUTH: &str = crate::fork::helper_official_auth::REQUEST;
pub(super) const CANCEL_REQUEST: &str = "helper/cancelRequest";

/// Cancels remembered for requests that have not begun yet.
const TOMBSTONES: usize = 256;

/// What answers the helper's requests: the protocol server, installed once it is built.
#[async_trait]
pub(crate) trait HelperRequests: Send + Sync {
    /// `helper/authorizeAppTool`; `cancel` fires when the helper abandons it.
    async fn authorize_app_tool(
        &self,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value, RpcError>;

    /// `helper/sampleModel`; `cancel` fires when the helper abandons it.
    async fn sample_model(
        &self,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value, RpcError>;

    /// `helper/elicitation` (F3b(c) PR 2); `cancel` fires when the helper abandons the question (its call ended).
    /// Unanswered by default, so an answerer without the relay refuses it.
    async fn elicitation(
        &self,
        _params: Value,
        _cancel: CancellationToken,
    ) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found(ELICITATION))
    }

    /// `interaction/browserList` or `interaction/browserExecute` (F4b): forwarded to the Host after the session is
    /// checked to be one of this agent's. `params` still carries `requestKey`; the implementation removes it before the
    /// Host sees the request.
    async fn browser_request(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found(method))
    }

    /// `interaction/requestOfficialMcpAuthHeaders` from the helper: always answers `{ok, ...}` (a failure is
    /// `official_auth_unavailable`), never an error. Refused by default, so an answerer without the relay refuses it.
    async fn official_auth(&self, _params: Value) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found(OFFICIAL_AUTH))
    }

    /// The direct parent of a subagent session (F4-D7); `None` for a session that is not a subagent.
    async fn session_parent(&self, _session: &str) -> Option<String> {
        None
    }

    /// `helper/session/delta`: a live plugin UI delta for `session`'s stream (one of Node's four `pluginUi.*` ops).
    /// Called in the helper connection's read loop, so it must not block.
    fn session_delta(&self, session: &str, delta: Value);

    /// The workspace `helper/session/open` names for `session`, as its row holds it: `{workspacePath: directory,
    /// workspaceIdentity?: workspace_id}` (F3 "Session open and close"). `None` when the store has no row or draft.
    async fn session_workspace(&self, session: &str) -> Option<Value>;

    /// The execution worktree `session` runs in, when it has one whose directory exists; `None` otherwise
    /// (`helper/session/open` `executionDirectory`, F3 "Session open and close").
    async fn session_execution_directory(&self, _session: &str) -> Option<String> {
        None
    }

    /// The top-level session a subagent session runs under; `None` for a session that is its own root
    /// (`helper/session/open` `rootSessionId`, F3 "Session open and close").
    async fn session_root(&self, _session: &str) -> Option<String> {
        None
    }
}

#[derive(Default)]
pub(super) struct Requests {
    answers: Option<Weak<dyn HelperRequests>>,
    /// Running requests by key, with the generation that sent them.
    pub(super) live: HashMap<String, (u64, CancellationToken)>,
    cancelled: VecDeque<String>,
}

impl NodeHelper {
    pub(crate) fn set_requests(&self, answers: Weak<dyn HelperRequests>) {
        self.requests.lock_unpoisoned().answers = Some(answers);
    }

    /// A request of `generation`'s process.
    pub(super) async fn helper_request(
        &self,
        generation: u64,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        // F3b(b): the replace answers at once and has no requestKey: nothing waits on it, nothing can cancel it.
        if method == super::app_tools::APP_TOOLS_REPLACE {
            return self.replace_app_tools(generation, &params);
        }
        let browser = method == BROWSER_LIST || method == BROWSER_EXECUTE;
        let official_auth = method == OFFICIAL_AUTH;
        let elicitation = method == ELICITATION;
        if method != AUTHORIZE_APP_TOOL
            && method != SAMPLE_MODEL
            && !browser
            && !official_auth
            && !elicitation
        {
            return Err(RpcError::method_not_found(method));
        }
        let Some(key) = params
            .get("requestKey")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
        else {
            return Err(RpcError::invalid_params("requestKey is required"));
        };
        let Some(answers) = self.answers() else {
            return Err(unavailable("the agent does not answer helper requests yet"));
        };
        let cancel = self.begin(generation, &key);
        if browser || official_auth {
            // The helper abandons a relayed call with `helper/cancelRequest`; the Host's own cancel is the broker's.
            // `requestKey` stays in `params`: the relay (`relay_browser`, `helper_official_auth::relay`) is the one
            // layer that removes it.
            let result = tokio::select! {
                result = async {
                    if browser {
                        answers.browser_request(method, params).await
                    } else {
                        answers.official_auth(params).await
                    }
                } => result,
                () = cancel.cancelled() => Err(unavailable(if browser {
                    "the browser request was abandoned"
                } else {
                    "the relayed request was abandoned"
                })),
            };
            self.requests.lock_unpoisoned().live.remove(&key);
            return result;
        }
        let result = if method == SAMPLE_MODEL {
            answers.sample_model(params, cancel).await
        } else if elicitation {
            answers.elicitation(params, cancel).await
        } else {
            answers.authorize_app_tool(params, cancel).await
        };
        self.requests.lock_unpoisoned().live.remove(&key);
        result
    }

    pub(super) fn answers(&self) -> Option<std::sync::Arc<dyn HelperRequests>> {
        self.requests
            .lock_unpoisoned()
            .answers
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// The request's cancel. It starts cancelled when its cancel came first, or when its process is already gone:
    /// `serve` spawns the request, so the link can drop before it begins, after [`Self::requests_lost`] ran.
    fn begin(&self, generation: u64, key: &str) -> CancellationToken {
        let cancel = CancellationToken::new();
        let mut requests = self.requests.lock_unpoisoned();
        if let Some(position) = requests.cancelled.iter().position(|known| known == key) {
            requests.cancelled.remove(position);
            cancel.cancel();
        }
        if !self.with_running(generation, |_| ()) {
            cancel.cancel();
        }
        requests
            .live
            .insert(key.to_owned(), (generation, cancel.clone()));
        cancel
    }

    /// `helper/cancelRequest {requestKey}`.
    pub(super) fn cancel_request(&self, params: &Value) {
        let Some(key) = params.get("requestKey").and_then(Value::as_str) else {
            return;
        };
        let mut requests = self.requests.lock_unpoisoned();
        match requests.live.get(key) {
            Some((_, cancel)) => cancel.cancel(),
            None => {
                if requests.cancelled.len() == TOMBSTONES {
                    requests.cancelled.pop_front();
                }
                requests.cancelled.push_back(key.to_owned());
            }
        }
    }

    /// `generation`'s process is gone: nobody waits for its requests' answers.
    pub(super) fn requests_lost(&self, generation: u64) {
        let requests = self.requests.lock_unpoisoned();
        for (sent_by, cancel) in requests.live.values() {
            if *sent_by == generation {
                cancel.cancel();
            }
        }
    }
}
