//! Fork: `session/debug`, the Developer Tools snapshot (Node `querySessionDebug`; specs/fork-rust-session-debug.md).
//!
//! The records are kept by the sessions as their completed requests arrive (crate::session_debug); this method only
//! reads them. It never opens a stored session: the pane polls it every second.

use rust_cli_kernel_api::ids::SessionId;
use rust_cli_protocol_core::rpc::RpcError;
use serde_json::Value;

use crate::server::{SESSION_UNAVAILABLE, Server};

/// `sessionDebugParamsSchema`: `{sessionId: string(min 1)}`, strict.
fn parse(params: &Value) -> Result<SessionId, RpcError> {
    let invalid = || RpcError::invalid_params("Invalid params");
    let fields = params.as_object().ok_or_else(invalid)?;
    let id = fields
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(invalid)?;
    if fields.len() != 1 {
        return Err(invalid());
    }
    Ok(SessionId::new(id))
}

pub(super) async fn debug(server: &Server, params: &Value) -> Result<Value, RpcError> {
    let session = parse(params)?;
    let open = server.bridge.get(&session);
    // Node `querySessionDebug`: the open session's record, then a detached child's, then `sessionUnavailable`.
    if let Some(snapshot) = open.as_ref().and_then(|live| live.sink.debug_snapshot()) {
        return Ok(snapshot);
    }
    if let Some(snapshot) = server.context.child_debug.snapshot(session.as_str()) {
        return Ok(snapshot);
    }
    match open {
        Some(live) => Ok(live.sink.empty_debug_snapshot()),
        None => Err(RpcError::new(
            SESSION_UNAVAILABLE,
            format!("Session not found: {}", session.as_str()),
        )),
    }
}

#[cfg(test)]
#[path = "session_debug_tests.rs"]
mod tests;
