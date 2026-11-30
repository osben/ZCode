//! Node's own nested AGENTS.md step, replayed (specs/fork-rust-nested-agents-md.md, section 6). The golden is written by
//! `scripts/rust-cli/nested-agents-md-goldens.ts`, which runs Node's `appendNestedInstructions` (the real discovery, history
//! probe, result budget and file system adapter) on each scenario. Each case gives the files, the history and the calls of
//! one batch; the result text of every call must end exactly as Node's.

use async_trait::async_trait;
use rust_cli_kernel_api::env::{
    EnvError, EnvFacts, EnvPath, FileContent, OperationContext, ReadFile, WorkspaceRef, WriteFile,
    WriteReceipt,
};
use rust_cli_kernel_api::env_files::{FileStat, StatFile};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId, ToolUseId};
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, Message, ToolResultContent, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::nested_instructions::{
    NestedCall, NestedReservation, append, result_budget_bytes,
};
use rust_cli_kernel_api::testing::MemoryEnvironment;
use serde_json::Value;

use super::*;

const GOLDEN: &str = include_str!("../tests/golden/nested-agents-md.json");
const POSIX_ROOT: &str = "/tmp/nested-goldens";
const WINDOWS_ROOT: &str = "C:\\r";

/// A Windows file system ignores letter case: the memory environment keeps lower case keys and this asks for them.
struct Folded(MemoryEnvironment);

#[async_trait]
impl Files for Folded {
    async fn read_file(
        &self,
        workspace: &WorkspaceRef,
        request: ReadFile,
    ) -> Result<FileContent, EnvError> {
        let path = EnvPath::new(request.path.as_str().to_lowercase());
        self.0.read_file(workspace, ReadFile { path }).await
    }

    async fn write_file(
        &self,
        workspace: &WorkspaceRef,
        context: OperationContext,
        request: WriteFile,
    ) -> Result<WriteReceipt, EnvError> {
        self.0.write_file(workspace, context, request).await
    }

    async fn stat(
        &self,
        workspace: &WorkspaceRef,
        request: StatFile,
    ) -> Result<Option<FileStat>, EnvError> {
        let path = EnvPath::new(request.path.as_str().to_lowercase());
        self.0.stat(workspace, StatFile { path }).await
    }
}

fn file_bytes(spec: &Value) -> Vec<u8> {
    if let Some(text) = spec.as_str() {
        return text.as_bytes().to_vec();
    }
    if let Some(hex) = spec.get("hex").and_then(Value::as_str) {
        return (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
            .collect();
    }
    let mut out = Vec::new();
    for part in spec["parts"].as_array().expect("parts") {
        let text = part[0].as_str().expect("part text");
        let count = usize::try_from(part[1].as_u64().expect("part count")).expect("count");
        out.extend(text.repeat(count).as_bytes());
    }
    out
}

/// `$ROOT` is the scenario's root, `$ROOTJ` the same spelling inside a JSON string.
fn expand(text: &str, root: &str) -> String {
    let escaped = serde_json::to_string(root).expect("json");
    text.replace("$ROOTJ", &escaped[1..escaped.len() - 1])
        .replace("$ROOT", root)
}

fn expand_value(value: &Value, root: &str) -> Value {
    match value {
        Value::String(text) => Value::String(expand(text, root)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| expand_value(item, root)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(name, item)| (name.clone(), expand_value(item, root)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn assistant(id: &str, name: &str, input: Value) -> Message {
    Message::Assistant(AssistantMessage {
        id: MessageId::new(format!("a-{id}")),
        content: vec![ContentBlock::ToolUse {
            id: ToolUseId::new(id),
            name: name.to_owned(),
            input,
        }],
        model: "m".to_owned(),
        stop_reason: None,
        usage: None,
    })
}

fn result(id: &str, text: &str, is_error: bool) -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new(format!("u-{id}")),
        content: vec![ContentBlock::ToolResult {
            tool_use_id: ToolUseId::new(id),
            content: vec![ToolResultContent::Text {
                text: text.to_owned(),
            }],
            is_error,
        }],
        origin: UserOrigin::ToolResult {
            assistant: MessageId::new(format!("a-{id}")),
        },
    })
}

fn facts(platform: &str, root: &str) -> EnvFacts {
    EnvFacts {
        cwd: EnvPath::new(root),
        platform: platform.to_owned(),
        os_version: String::new(),
        shell: "bash".to_owned(),
        is_git_repo: false,
        home: None,
        uid: None,
    }
}

/// Runs one case; the failures it finds.
async fn run(case: &Value) -> Vec<String> {
    let name = case["name"].as_str().expect("name");
    let platform = case["platform"].as_str().expect("platform");
    let windows = platform == "win32";
    let root = if windows { WINDOWS_ROOT } else { POSIX_ROOT };
    let separator = if windows { '\\' } else { '/' };
    let absolute = |relative: &str| {
        format!(
            "{root}{separator}{}",
            relative.replace('/', &separator.to_string())
        )
    };
    let mut env = MemoryEnvironment::new(facts(platform, &absolute("ws")));
    for (path, spec) in case["files"].as_object().expect("files") {
        let key = absolute(path);
        let key = if windows { key.to_lowercase() } else { key };
        env = env.with_bytes(&key, &file_bytes(spec));
    }
    let workspace = WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new(absolute(case["workspace"].as_str().expect("workspace"))),
    };
    let cwd = absolute(case["cwd"].as_str().expect("cwd"));
    let root_sources: Vec<String> = case["rootSources"]
        .as_array()
        .expect("rootSources")
        .iter()
        .map(|path| absolute(path.as_str().expect("path")))
        .collect();
    let mut window = Vec::new();
    for step in case["history"].as_array().expect("history") {
        let id = step["id"].as_str().expect("id");
        window.push(assistant(
            id,
            step["name"].as_str().expect("name"),
            expand_value(&step["input"], root),
        ));
        window.push(result(
            id,
            &expand(step["text"].as_str().expect("text"), root),
            step["isError"].as_bool().expect("isError"),
        ));
    }
    let folded;
    let files: &dyn Files = if windows {
        folded = Folded(env);
        &folded
    } else {
        &env
    };
    let visible: Vec<&Message> = window.iter().collect();
    let session = SessionId::new("golden");
    let misses = Misses::default();
    let env = Env {
        files,
        workspace: &workspace,
        session: &session,
        paths: Paths::new(platform),
        live_cwd: &cwd,
        root_sources: &root_sources,
        misses: &misses,
        now_ms: 0,
    };
    let mut reservation = NestedReservation::default();
    let mut failures = Vec::new();
    for (index, call) in case["calls"].as_array().expect("calls").iter().enumerate() {
        let tool = call["tool"].as_str().expect("tool");
        let input = expand_value(&call["input"], root);
        let text = String::from_utf8(file_bytes(&call["text"])).expect("text");
        let nested = NestedCall {
            session: &session,
            workspace: &workspace,
            tool,
            input: &input,
            text: &text,
        };
        let reminder = env.reminder(&nested, &visible, &mut reservation).await;
        // The result text ends as Node's does: the reminder after a blank line, or nothing.
        let mut content = vec![ToolResultContent::Text { text: text.clone() }];
        if let Some(reminder) = &reminder {
            append(&mut content, reminder);
        }
        let got = content[0].text().expect("text").to_owned();
        let want = match call["reminder"].as_str() {
            Some(reminder) => format!("{text}\n\n{}", expand(reminder, root)),
            None => text.clone(),
        };
        if got != want {
            failures.push(format!(
                "{name} (call {index}, {tool}):\n  want {}\n  got  {}",
                clip(&want),
                clip(&got)
            ));
        }
    }
    failures
}

fn clip(text: &str) -> String {
    const LIMIT: usize = 700;
    let tail = text.len().saturating_sub(LIMIT);
    let start = (tail..=text.len())
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(0);
    format!("{:?}", &text[start..])
}

#[tokio::test]
async fn the_result_budgets_are_the_node_handlers() {
    let golden: Value = serde_json::from_str(GOLDEN).expect("golden");
    for (tool, budget) in golden["budgets"].as_object().expect("budgets") {
        assert_eq!(
            result_budget_bytes(tool) as u64,
            budget.as_u64().expect("budget"),
            "{tool}"
        );
    }
    assert_eq!(
        result_budget_bytes("SomeOtherTool") as u64,
        golden["defaultBudget"].as_u64().expect("default")
    );
}

#[tokio::test]
async fn every_scenario_ends_with_the_text_node_gives() {
    let golden: Value = serde_json::from_str(GOLDEN).expect("golden");
    let cases = golden["cases"].as_array().expect("cases");
    assert!(cases.len() >= 70, "the golden has {} cases", cases.len());
    let mut failures = Vec::new();
    for case in cases {
        failures.extend(run(case).await);
    }
    assert!(
        failures.is_empty(),
        "{} of {} calls differ from Node:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}
