//! Fork: the relay of the Node helper's official-auth request (specs/fork-rust-official-auth-plugins.md).
//!
//! The helper hosts the official-auth MCP servers and the command endpoint. It holds no credential: before each
//! request to zcode-server (or each message to a stdio plugin) it sends `interaction/requestOfficialMcpAuthHeaders`
//! here, and Rust asks the Host, which owns the credential, resolves it, and checks the origin again.
//!
//! This layer is the only one between the helper and the Host for this method:
//! - the params are checked against the Host's strict schema (a field the schema does not know is a refusal, so the
//!   helper cannot smuggle anything else through);
//! - the workspace key must follow Node's key rule on the same params (`workspaceIdentity?.trim() || workspacePath`) and
//!   be one Rust itself named to the helper (the Host routes by workspace key as well). What is enforced is key
//!   membership in an insert-only set of the workspaces this agent gave the helper; the set is never pruned while the
//!   process runs (it holds one short string per workspace the agent opened), and Node's agent has no such set to mirror;
//! - the answer is rebuilt from known fields, so an unexpected Host or helper payload never passes through;
//! - every failure (bad params, unknown workspace, no Host, timeout, malformed answer) is an `ok: false` answer with
//!   `official_auth_unavailable`, never an error that a caller could read as "no identity needed";
//! - header values are never logged: the log lines carry ids and the result kind only, and the answer type prints
//!   nothing.

use std::future::Future;

use serde_json::{Map, Value, json};

/// The reverse request the Host answers (`zcodeProtocolMethods.interactionRequestOfficialMcpAuthHeaders`).
pub(crate) const REQUEST: &str = "interaction/requestOfficialMcpAuthHeaders";

/// The bound of one Host round trip, the attach acknowledgement included. The Host answers from memory except for a
/// credential refresh, so a request that takes longer is treated as unavailable.
pub(crate) const LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

const UNAVAILABLE: &str = "official_auth_unavailable";
/// The reasons the Host may answer (`OFFICIAL_MCP_AUTH_PORT_FAILURE_REASONS`).
const REASONS: [&str; 3] = [
    UNAVAILABLE,
    "official_auth_plan_required",
    "official_mcp_origin_untrusted",
];
const CONSUMERS: [&str; 2] = ["mcp-server", "plugin-command"];
const PARAM_KEYS: [&str; 6] = [
    "requestId",
    "workspace",
    "pluginId",
    "consumer",
    "mcpKey",
    "targetOrigin",
];
const WORKSPACE_KEYS: [&str; 3] = ["workspacePath", "workspaceIdentity", "workspaceKey"];

fn refusal(reason: &str) -> Value {
    json!({"ok": false, "reason": reason})
}

fn text<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

/// The helper's params after the schema check, with `requestKey` (the helper's own correlation) removed.
struct Checked {
    params: Value,
    key: String,
    plugin: String,
    request: String,
}

/// The Host's `zcodeOfficialMcpAuthHeadersRequestParamsSchema`: strict keys, `requestId`/`pluginId`/`targetOrigin`
/// non-empty, `mcpKey` required for `mcp-server` and forbidden for `plugin-command`.
fn check(params: &Value) -> Result<Checked, &'static str> {
    let object = params.as_object().ok_or("params are not an object")?;
    let mut object = object.clone();
    object.remove("requestKey");
    if object.keys().any(|key| !PARAM_KEYS.contains(&key.as_str())) {
        return Err("params have a field the Host does not know");
    }
    let request = text(&object, "requestId").ok_or("requestId is required")?;
    let plugin = text(&object, "pluginId").ok_or("pluginId is required")?;
    text(&object, "targetOrigin").ok_or("targetOrigin is required")?;
    let command = match object.get("consumer") {
        None => false,
        Some(Value::String(consumer)) if CONSUMERS.contains(&consumer.as_str()) => {
            consumer == "plugin-command"
        }
        Some(_) => return Err("consumer is not known"),
    };
    match (object.get("mcpKey"), command) {
        (Some(_), true) => return Err("plugin-command must not carry mcpKey"),
        (None, false) => return Err("mcpKey is required for mcp-server"),
        (Some(key), false) if key.as_str().is_none_or(|key| key.trim().is_empty()) => {
            return Err("mcpKey is empty");
        }
        _ => {}
    }
    let workspace = object
        .get("workspace")
        .and_then(Value::as_object)
        .ok_or("workspace is required")?;
    if workspace
        .keys()
        .any(|key| !WORKSPACE_KEYS.contains(&key.as_str()))
    {
        return Err("workspace has a field the Host does not know");
    }
    let path = text(workspace, "workspacePath").ok_or("workspacePath is required")?;
    let key = text(workspace, "workspaceKey").ok_or("workspaceKey is required")?;
    let identity = match workspace.get("workspaceIdentity") {
        None => None,
        Some(identity) => Some(
            identity
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or("workspaceIdentity is empty")?,
        ),
    };
    // Node's key rule (`workspaceIdentity?.trim() || workspacePath`), checked on the same params: the key cannot name a
    // workspace other than the one the params describe.
    if key != identity.unwrap_or(path) {
        return Err("workspaceKey is not the identity or the path of the workspace");
    }
    Ok(Checked {
        key: key.to_owned(),
        plugin: plugin.to_owned(),
        request: request.to_owned(),
        params: Value::Object(object),
    })
}

/// The Host's answer, rebuilt from known fields: `{ok: true, headers}` with string values, or `{ok: false, reason}`
/// with a known reason. Anything else is `None`.
fn rebuild(answer: &Value) -> Option<Value> {
    let object = answer.as_object()?;
    match object.get("ok")?.as_bool()? {
        true => {
            if object.len() != 2 {
                return None;
            }
            let headers = object.get("headers")?.as_object()?;
            let mut clean = Map::new();
            for (name, value) in headers {
                clean.insert(name.clone(), Value::String(value.as_str()?.to_owned()));
            }
            Some(json!({"ok": true, "headers": clean}))
        }
        false => {
            if object.len() != 2 {
                return None;
            }
            let reason = object.get("reason")?.as_str()?;
            REASONS.contains(&reason).then(|| refusal(reason))
        }
    }
}

/// Relays one helper request. `owned` says whether Rust named the workspace key to the helper; `host` asks the Host
/// (and applies its bound). Never fails: see the module notes.
pub(crate) async fn relay<Owned, Host, HostFut>(params: &Value, owned: Owned, host: Host) -> Value
where
    Owned: FnOnce(&str) -> bool,
    Host: FnOnce(Value) -> HostFut,
    HostFut: Future<Output = Result<Value, String>>,
{
    let checked = match check(params) {
        Ok(checked) => checked,
        Err(reason) => {
            tracing::warn!(
                event = "helper.official_auth.refused",
                reason,
                "the helper's official-auth request is refused"
            );
            return refusal(UNAVAILABLE);
        }
    };
    if !owned(&checked.key) {
        tracing::warn!(
            event = "helper.official_auth.workspace_not_owned",
            plugin = %checked.plugin,
            request = %checked.request,
            "the helper's official-auth request names a workspace this agent did not give it"
        );
        return refusal(UNAVAILABLE);
    }
    match host(checked.params).await {
        Ok(answer) => rebuild(&answer).unwrap_or_else(|| {
            tracing::warn!(
                event = "helper.official_auth.bad_answer",
                plugin = %checked.plugin,
                request = %checked.request,
                "the Host's official-auth answer has an unexpected shape"
            );
            refusal(UNAVAILABLE)
        }),
        Err(failure) => {
            // `failure` names a step ("did not reply in time", a JSON-RPC code), never a header value.
            tracing::info!(
                event = "helper.official_auth.host_failed",
                plugin = %checked.plugin,
                request = %checked.request,
                failure,
                "the Host did not answer the official-auth request"
            );
            refusal(UNAVAILABLE)
        }
    }
}

#[cfg(test)]
#[path = "helper_official_auth_tests.rs"]
mod tests;
