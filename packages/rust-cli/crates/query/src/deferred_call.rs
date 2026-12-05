//! Fork (specs/fork-rust-tool-search-mode.md): unwrapping `DeferredToolCall` before dispatch (Node `tool/deferred-call.ts`,
//! `resolveDeferredToolCall`). The model sends `{name, input}`; the call then runs, is permission-checked, hooked and
//! reported as the target tool. The assistant message in the history keeps the wrapper the model sent, so the request copy
//! needs no re-wrapping and a cold resume replays the same bytes.

use std::sync::Arc;

use rust_cli_kernel_api::tool::Tool;
use rust_cli_kernel_api::tool_names::{DEFERRED_TOOL_CALL, TOOL_SEARCH};
use rust_cli_kernel_api::tool_search::is_deferred;
use serde_json::Value;

/// What a call becomes.
#[derive(Debug, PartialEq)]
pub(crate) enum Resolved {
    /// Not a wrapper: dispatched as it is.
    Direct,
    /// The wrapped call: the target tool and its input.
    Target { name: String, input: Value },
    /// The wrapper is refused; the text is the tool result (before the `<tool_use_error>` wrapping).
    Refused(String),
}

/// `available` is whether this request carried the wrapper (local mode on, the tool in the session's set). `find` looks a
/// name up among the session's tools.
pub(crate) fn resolve(
    available: bool,
    find: impl Fn(&str) -> Option<Arc<dyn Tool>>,
    name: &str,
    input: &Value,
) -> Resolved {
    if name != DEFERRED_TOOL_CALL {
        return Resolved::Direct;
    }
    if !available {
        return Resolved::Refused("DeferredToolCall is not available for this request.".to_owned());
    }
    // Node's schema is strict: exactly `name` (non-empty string) and `input` (object).
    let Some(object) = input.as_object() else {
        return Resolved::Refused("Invalid DeferredToolCall input.".to_owned());
    };
    let target = object.get("name").and_then(Value::as_str);
    let arguments = object.get("input").filter(|value| value.is_object());
    let (Some(target), Some(arguments), 2) = (
        target.filter(|name| !name.is_empty()),
        arguments,
        object.len(),
    ) else {
        return Resolved::Refused("Invalid DeferredToolCall input.".to_owned());
    };
    let Some(tool) = find(target) else {
        return Resolved::Refused(format!("Tool not available in this request: {target}"));
    };
    if target == TOOL_SEARCH
        || target == DEFERRED_TOOL_CALL
        || tool.name() == TOOL_SEARCH
        || !is_deferred(tool.as_ref())
    {
        return Resolved::Refused(format!(
            "Call {target} directly using its normal tool call; DeferredToolCall only accepts deferred tools."
        ));
    }
    Resolved::Target {
        name: tool.name().to_owned(),
        input: arguments.clone(),
    }
}

#[cfg(test)]
#[path = "deferred_call_tests.rs"]
mod tests;
