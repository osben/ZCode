//! Fork (project memory, slice 4): the file tools of a run with its own read state and working directory (the memory agent's).
//! Node gives that agent a copy of Main's read state and the directory captured when the extraction was scheduled; neither follows
//! Main afterwards.

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::env::{
    EnvFacts, EnvPath, OperationContext, Origin, ReadFile, WorkspaceRef,
};
use rust_cli_kernel_api::ids::{
    EnvironmentId, Generation, MachineName, OperationId, RunId, SessionId,
};
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::message::ToolResultContent;
use rust_cli_kernel_api::orchestration::IsolatedFiles;
use rust_cli_kernel_api::permission::{PermissionMode, PermissionRules};
use rust_cli_kernel_api::testing::{
    MemoryEnvironment, OpsOverride, ScriptedInteractions, controller_services, machine,
};
use rust_cli_kernel_api::tool::{Tool, ToolOutput, ToolUseContext};
use rust_cli_policy::PolicyGate;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::file_state::{Baseline, FileState};
use crate::{FileTools, ReadFileState, ReadTool, WriteTool};

const MAIN: &str = "sess_main";
const AGENT: &str = "sess_main/memory-agent-0";

/// The session operations of a run that keeps its own files.
struct Isolated(IsolatedFiles);

#[async_trait]
impl OpsOverride for Isolated {
    fn isolated_files(&self) -> Option<IsolatedFiles> {
        Some(self.0.clone())
    }
}

struct Rig {
    env: Arc<MemoryEnvironment>,
    state: Arc<ReadFileState>,
    read: Arc<dyn Tool>,
    write: Arc<dyn Tool>,
}

fn facts() -> EnvFacts {
    EnvFacts {
        cwd: EnvPath::new("/work"),
        platform: "darwin".into(),
        os_version: "x".into(),
        shell: "zsh".into(),
        is_git_repo: false,
        home: None,
        uid: None,
    }
}

fn rig(env: MemoryEnvironment) -> Rig {
    let state = Arc::new(ReadFileState::default());
    let gate = Arc::new(PolicyGate::new(PermissionRules::default()));
    let files = FileTools::new(state.clone(), gate);
    Rig {
        env: Arc::new(env),
        state,
        read: Arc::new(ReadTool::new(files.clone())),
        write: Arc::new(WriteTool::new(files)),
    }
}

/// A call as the session `MAIN` makes it, or as the memory agent makes it for the same session.
fn context(rig: &Rig, isolated: bool) -> ToolUseContext {
    let session = SessionId::new(MAIN);
    let ops: Arc<dyn rust_cli_kernel_api::orchestration::SessionOps> = if isolated {
        Arc::new(Isolated(IsolatedFiles {
            read_state: SessionId::new(AGENT),
            working_directory: EnvPath::new("/work/sub"),
        }))
    } else {
        Arc::new(rust_cli_kernel_api::testing::NoSession)
    };
    ToolUseContext {
        session: session.clone(),
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/work"),
        },
        mode: PermissionMode::Default,
        base_mode: PermissionMode::Default,
        machine: machine(rig.env.clone()),
        controller: controller_services(rig.env.clone()),
        interactions: Arc::new(ScriptedInteractions::default()),
        session_ops: ops,
        operation: OperationContext::new(
            EnvironmentId::new("local"),
            Generation::new("g"),
            OperationId::new("op_1"),
            Origin::Agent {
                session,
                run: RunId::new("run_1"),
            },
        ),
        ..rust_cli_kernel_api::testing::tool_use_context()
    }
}

async fn call(rig: &Rig, tool: &Arc<dyn Tool>, isolated: bool, input: Value) -> ToolOutput {
    let (progress, _updates) = mpsc::channel(4);
    tool.call(input, context(rig, isolated), progress)
        .await
        .expect("the call runs")
}

fn text(output: &ToolOutput) -> String {
    match &output.content[0] {
        ToolResultContent::Text { text } => text.clone(),
        other => panic!("{other:?}"),
    }
}

async fn disk(rig: &Rig, path: &str) -> Option<String> {
    let read = rig
        .env
        .read_file(
            &WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/work"),
            },
            ReadFile {
                path: EnvPath::new(path),
            },
        )
        .await
        .ok()?;
    String::from_utf8(read.bytes).ok()
}

fn has(rig: &Rig, session: &str, path: &str) -> bool {
    rig.state
        .get_at(&SessionId::new(session), &MachineName::primary(), path)
        .is_some()
}

#[tokio::test]
async fn a_relative_write_lands_in_the_directory_captured_at_scheduling() {
    let rig = rig(MemoryEnvironment::new(facts()));
    let output = call(
        &rig,
        &rig.write,
        true,
        json!({"file_path": "x.md", "content": "fact"}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert_eq!(disk(&rig, "/work/sub/x.md").await.as_deref(), Some("fact"));
    assert_eq!(disk(&rig, "/work/x.md").await, None);
}

#[tokio::test]
async fn the_agents_reads_and_writes_stay_in_its_own_table() {
    let rig = rig(MemoryEnvironment::new(facts()).with_file("/work/sub/a.md", "alpha"));
    // Main read `a.md` before the extraction was scheduled and kept the record; the agent's table starts as a copy of it.
    let main = SessionId::new(MAIN);
    let agent = SessionId::new(AGENT);
    let machine_name = MachineName::primary();
    let version = rig
        .env
        .read_file(
            &WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/work"),
            },
            ReadFile {
                path: EnvPath::new("/work/sub/a.md"),
            },
        )
        .await
        .unwrap()
        .version;
    let record = FileState {
        content: "alpha".to_owned(),
        baseline: Baseline::Version(version),
        offset: None,
        limit: None,
        partial: false,
        not_in_context: false,
    };
    rig.state
        .set_at(&main, &machine_name, "/work/sub/a.md", record);
    rig.state.fork(&main, &agent);
    // The agent writes a new file and reads another; Main's table sees neither.
    call(
        &rig,
        &rig.write,
        true,
        json!({"file_path": "new.md", "content": "n"}),
    )
    .await;
    assert!(has(&rig, AGENT, "/work/sub/new.md"));
    assert!(!has(&rig, MAIN, "/work/sub/new.md"));
    // Main reads during the run: the agent does not see it, Main keeps its record of `a.md`.
    rig.state.set_at(
        &main,
        &machine_name,
        "/work/later.md",
        FileState {
            content: "later".to_owned(),
            baseline: Baseline::Content,
            offset: None,
            limit: None,
            partial: false,
            not_in_context: false,
        },
    );
    assert!(!has(&rig, AGENT, "/work/later.md"));
    assert!(has(&rig, MAIN, "/work/sub/a.md"));
    assert!(has(&rig, AGENT, "/work/sub/a.md"));
}

#[tokio::test]
async fn a_read_of_the_agent_is_recorded_in_its_table_and_not_in_mains() {
    let rig = rig(MemoryEnvironment::new(facts()).with_file("/work/sub/a.md", "alpha"));
    let output = call(&rig, &rig.read, true, json!({"file_path": "a.md"})).await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(has(&rig, AGENT, "/work/sub/a.md"));
    assert!(!has(&rig, MAIN, "/work/sub/a.md"));
    // The same call of Main resolves against the workspace root and records under Main's key.
    let output = call(&rig, &rig.read, false, json!({"file_path": "sub/a.md"})).await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(has(&rig, MAIN, "/work/sub/a.md"));
}
