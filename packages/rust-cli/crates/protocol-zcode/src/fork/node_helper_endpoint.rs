//! Fork: the official command endpoint's env for a session (specs/fork-rust-official-auth-plugins.md, E1).
//!
//! The endpoint runs in the helper (Node's `createOfficialCommandEndpoint`): a private socket plus a random token per
//! session. Rust asks the helper for the pair once per session and generation, and the Bash tool puts it in the env of
//! that session's commands, as Node's execution-port wrapper does. The token is a bearer for the allowed
//! `/api/v1/sites` routes only; the identity headers stay in the endpoint's memory for one request.
//!
//! Only the two names below are accepted from the helper, so it cannot put any other variable in a command's env.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::machine::SessionCommandEnv;
use serde_json::{Value, json};

use super::NodeHelper;

const ENV: &str = "helper/officialEndpoint/env";
const RELEASE: &str = "helper/officialEndpoint/release";
pub const ENDPOINT_ENV: &str = "ZCODE_OFFICIAL_ENDPOINT";
pub const ENDPOINT_TOKEN_ENV: &str = "ZCODE_OFFICIAL_ENDPOINT_TOKEN";
/// The official plugin whose commands use the endpoint (Node `OFFICIAL_COMMAND_ROUTES`).
const SITE_SERVER_PREFIX: &str = "plugin:zcode-site:";

/// The env pair of one session in one helper generation.
pub(super) type Cached = (u64, BTreeMap<String, String>);

/// The pair from the helper's answer: exactly the two names, string values. Anything else is `None`.
pub(super) fn parse_env(answer: &Value) -> Option<BTreeMap<String, String>> {
    let env = answer.get("env")?.as_object()?;
    if env.len() != 2 {
        return None;
    }
    let mut pair = BTreeMap::new();
    for name in [ENDPOINT_ENV, ENDPOINT_TOKEN_ENV] {
        let value = env.get(name)?.as_str().filter(|value| !value.is_empty())?;
        pair.insert(name.to_owned(), value.to_owned());
    }
    Some(pair)
}

impl NodeHelper {
    /// Whether `session` has a helper-hosted official command plugin: only then is the helper asked (and started) for
    /// the endpoint env, so a session without zcode-site never pays for a Node process.
    pub fn official_endpoint_wanted(&self, session: &str) -> bool {
        self.catalog_for(session).is_some_and(|catalog| {
            catalog
                .servers
                .iter()
                .any(|server| server.starts_with(SITE_SERVER_PREFIX))
        })
    }

    /// The endpoint env of `session`, whose workspace is `workspace` (`{workspacePath, workspaceIdentity?}`); `None`
    /// when the helper cannot give it (commands then run without it and report signed-out, as Node does with an
    /// unavailable endpoint). Cached per session for the life of the helper process: its token is stable.
    pub async fn official_endpoint_env(
        &self,
        session: &str,
        workspace: &Value,
    ) -> Option<BTreeMap<String, String>> {
        self.remember_workspace(workspace);
        let (generation, peer) = self.acquire_link().await.ok()?;
        let _in_flight = super::InFlight {
            helper: self,
            generation,
        };
        if let Some((cached, env)) = self.endpoint_env.lock_unpoisoned().get(session)
            && *cached == generation
        {
            return Some(env.clone());
        }
        let params = json!({"sessionId": session, "workspace": workspace});
        let answer =
            tokio::time::timeout(self.timing.timeout_for(ENV), peer.request(ENV, &params)).await;
        let env = match answer {
            Ok(Ok(answer)) => {
                self.heard(generation);
                parse_env(&answer)
            }
            Ok(Err(_)) | Err(_) => None,
        };
        let Some(env) = env else {
            tracing::warn!(
                event = "helper.official_endpoint.env_unavailable",
                "the helper gave no command endpoint env for a session"
            );
            return None;
        };
        self.endpoint_env
            .lock_unpoisoned()
            .insert(session.to_owned(), (generation, env.clone()));
        Some(env)
    }

    /// The session is closing: the helper forgets its token. Starts nothing: a helper that is not running has nothing
    /// to forget.
    pub async fn official_endpoint_release(&self, session: &str) {
        let had = self
            .endpoint_env
            .lock_unpoisoned()
            .remove(session)
            .map(|(generation, _)| generation);
        let Some(generation) = had else {
            return;
        };
        let mut peer = None;
        self.with_running(generation, |running| peer = Some(running.peer.clone()));
        if let Some(peer) = peer {
            peer.notify(RELEASE, &json!({"sessionId": session})).await;
        }
    }
}

/// The Bash tool's source of the pair: only a session with the site plugin asks the helper, in the workspace its store
/// row names.
#[async_trait]
impl SessionCommandEnv for NodeHelper {
    async fn env_for(&self, session: &SessionId) -> Option<BTreeMap<String, String>> {
        if !self.official_endpoint_wanted(session.as_str()) {
            return None;
        }
        let (workspace, _key) = self.pipe_workspace(session.as_str()).await.ok()?;
        self.official_endpoint_env(session.as_str(), &workspace)
            .await
    }

    async fn release(&self, session: &SessionId) {
        self.official_endpoint_release(session.as_str()).await;
    }
}
