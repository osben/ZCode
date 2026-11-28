use async_trait::async_trait;
use rust_cli_kernel_api::tool::{
    PromptContext, ToolError, ToolOutput, ToolProgress, ToolUseContext,
};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;

struct Fake {
    name: &'static str,
    defer: bool,
}

#[async_trait]
impl Tool for Fake {
    fn name(&self) -> &str {
        self.name
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }
    fn description(&self, _context: &PromptContext) -> String {
        String::new()
    }
    fn should_defer(&self) -> bool {
        self.defer
    }
    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        unreachable!("never called")
    }
}

fn find(name: &str) -> Option<Arc<dyn Tool>> {
    let tool: Arc<dyn Tool> = match name {
        "WebFetch" => Arc::new(Fake {
            name: "WebFetch",
            defer: true,
        }),
        "Read" => Arc::new(Fake {
            name: "Read",
            defer: false,
        }),
        TOOL_SEARCH => Arc::new(Fake {
            name: TOOL_SEARCH,
            defer: false,
        }),
        _ => return None,
    };
    Some(tool)
}

fn call(input: Value) -> Resolved {
    resolve(true, find, DEFERRED_TOOL_CALL, &input)
}

#[test]
fn another_tool_is_dispatched_as_it_is() {
    assert_eq!(
        resolve(true, find, "Read", &json!({"file_path": "/x"})),
        Resolved::Direct
    );
}

#[test]
fn a_deferred_target_is_unwrapped_with_its_input() {
    assert_eq!(
        call(json!({"name": "WebFetch", "input": {"url": "https://example.com"}})),
        Resolved::Target {
            name: "WebFetch".to_owned(),
            input: json!({"url": "https://example.com"})
        }
    );
}

#[test]
fn the_wrapper_is_refused_when_the_request_did_not_carry_it() {
    assert_eq!(
        resolve(
            false,
            find,
            DEFERRED_TOOL_CALL,
            &json!({"name": "WebFetch", "input": {}})
        ),
        Resolved::Refused("DeferredToolCall is not available for this request.".to_owned())
    );
}

#[test]
fn a_resident_or_control_target_is_called_directly() {
    for name in ["Read", TOOL_SEARCH, DEFERRED_TOOL_CALL] {
        let found = call(json!({"name": name, "input": {}}));
        if name == DEFERRED_TOOL_CALL {
            // No such tool in the session's set under this name.
            assert_eq!(
                found,
                Resolved::Refused(format!("Tool not available in this request: {name}"))
            );
        } else {
            assert_eq!(
                found,
                Resolved::Refused(format!(
                    "Call {name} directly using its normal tool call; DeferredToolCall only accepts deferred tools."
                )),
                "{name}"
            );
        }
    }
}

#[test]
fn an_unknown_target_and_a_malformed_input_are_refused() {
    assert_eq!(
        call(json!({"name": "Gone", "input": {}})),
        Resolved::Refused("Tool not available in this request: Gone".to_owned())
    );
    for bad in [
        json!({"name": "WebFetch"}),
        json!({"name": "", "input": {}}),
        json!({"name": "WebFetch", "input": "x"}),
        json!({"name": "WebFetch", "input": {}, "extra": 1}),
        json!("WebFetch"),
    ] {
        assert_eq!(
            call(bad.clone()),
            Resolved::Refused("Invalid DeferredToolCall input.".to_owned()),
            "{bad}"
        );
    }
}
