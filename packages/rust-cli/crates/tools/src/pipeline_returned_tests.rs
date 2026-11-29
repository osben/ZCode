//! Fork (specs/fork-rust-nested-agents-md.md, N2): `ToolExecution::returned` says the tool's call returned a result,
//! which is when Node appends its nested AGENTS.md reminder. An error-shaped output of a returned call counts; a
//! refused, malformed or failed call does not.

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::message::ToolResultContent;
use rust_cli_kernel_api::orchestration::{
    HookEvent, HookOutcome, HookRunner, PermissionAnswer, no_tool_start,
};
use rust_cli_kernel_api::permission::PermissionDecision;
use rust_cli_kernel_api::testing::FixedGate;
use rust_cli_kernel_api::tool::{Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::tests::context;
use super::*;

struct NoHooks;

#[async_trait]
impl HookRunner for NoHooks {
    async fn run(&self, _event: HookEvent, _cancel: CancellationToken) -> HookOutcome {
        HookOutcome::default()
    }
}

/// A Bash-like tool: its call returns an output (error-shaped or not) or fails.
struct Shaped(Result<bool, &'static str>);

#[async_trait]
impl Tool for Shaped {
    fn name(&self) -> &str {
        "Bash"
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }

    fn description(&self, _context: &rust_cli_kernel_api::tool::PromptContext) -> String {
        String::new()
    }

    async fn call(
        &self,
        _input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        match self.0 {
            Ok(is_error) => Ok(ToolOutput {
                content: vec![ToolResultContent::Text {
                    text: "Exit code 1".to_owned(),
                }],
                is_error,
                display: Value::Null,
            }),
            Err(message) => Err(ToolError::Failed {
                message: message.to_owned(),
            }),
        }
    }
}

async fn execute(tool: Shaped, decision: PermissionDecision, input: Value) -> ToolExecution {
    let pipeline = Pipeline::new(Arc::new(FixedGate(decision)), Arc::new(NoHooks));
    let (progress, _updates) = mpsc::channel(4);
    let answer = PermissionAnswer::Allow {
        remember: Vec::new(),
    };
    pipeline
        .execute(
            Arc::new(tool),
            input,
            context(answer),
            progress,
            no_tool_start(),
        )
        .await
}

fn allow() -> PermissionDecision {
    PermissionDecision::Allow {
        updated_input: None,
    }
}

#[tokio::test]
async fn a_call_that_produced_a_result_returned() {
    let ok = execute(Shaped(Ok(false)), allow(), json!({})).await;
    assert!(ok.returned && !ok.output.is_error);
}

#[tokio::test]
async fn a_non_zero_exit_is_an_error_shaped_output_of_a_call_that_ran() {
    let exit = execute(Shaped(Ok(true)), allow(), json!({})).await;
    assert!(exit.returned && exit.output.is_error);
}

#[tokio::test]
async fn a_failed_denied_or_malformed_call_did_not_return() {
    let failed = execute(Shaped(Err("boom")), allow(), json!({})).await;
    assert!(!failed.returned && failed.output.is_error);
    let denied = execute(
        Shaped(Ok(false)),
        PermissionDecision::Deny {
            message: "no".to_owned(),
        },
        json!({}),
    )
    .await;
    assert!(!denied.returned);
    let malformed = execute(Shaped(Ok(false)), allow(), json!("nope")).await;
    assert!(!malformed.returned);
}
