//! Fork (specs/fork-rust-tool-search-mode.md): `DeferredToolCall`, the local mode's wrapper that calls one deferred tool by
//! name (Node `tool/handlers/deferred-tool-call.ts`, `tool/deferred-call.ts`).
//!
//! The model sends `{name, input}`; the executor unwraps it before dispatch (`rust_cli_query` `deferred_call`), so the call
//! runs, is permission-checked and reports as the target tool. This tool therefore never runs itself: it exists so the
//! request carries its definition and so the registry answers to the name.

use async_trait::async_trait;
use rust_cli_kernel_api::permission::PermissionDecision;
use rust_cli_kernel_api::tool::{
    PromptContext, Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext,
};
use rust_cli_kernel_api::tool_names::DEFERRED_TOOL_CALL;
use rust_cli_prompts::Definition;
use serde_json::Value;
use tokio::sync::mpsc;

/// Node `MAX_CONTROL_RESULT_BYTES`: the cap of a control tool's result.
const MAX_CONTROL_RESULT_CHARS: usize = 100_000;

pub struct DeferredToolCallTool {
    definition: Definition,
    enabled: bool,
}

impl DeferredToolCallTool {
    /// `enabled` follows the search tool's process setting (`ToolCatalog`): without tool search there is nothing deferred.
    pub fn new(enabled: bool) -> Self {
        Self {
            definition: rust_cli_prompts::definition(DEFERRED_TOOL_CALL).clone(),
            enabled,
        }
    }
}

#[async_trait]
impl Tool for DeferredToolCallTool {
    fn name(&self) -> &str {
        DEFERRED_TOOL_CALL
    }

    fn input_schema(&self) -> Value {
        self.definition.schema.clone()
    }

    fn description(&self, _context: &PromptContext) -> String {
        self.definition.description.clone()
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The wrapper declares neither read-only nor concurrency-safe: the target's properties apply after unwrapping.
    fn is_read_only(&self, _input: &Value) -> bool {
        false
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn max_result_size_chars(&self) -> Option<usize> {
        Some(MAX_CONTROL_RESULT_CHARS)
    }

    async fn check_permissions(
        &self,
        _input: &Value,
        _context: &ToolUseContext,
    ) -> PermissionDecision {
        PermissionDecision::Allow {
            updated_input: None,
        }
    }

    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Failed {
            message: "DeferredToolCall must be resolved before tool execution.".to_owned(),
        })
    }
}
