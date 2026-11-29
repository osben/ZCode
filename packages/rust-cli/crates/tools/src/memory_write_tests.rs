//! Fork (project memory, slice 3): Write and Edit through the real pipeline and `PolicyGate` with a registered memory root,
//! the way Node's `runtime-memory-permission.test.ts` runs them at the real execution boundary.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::env::{EnvPath, OperationContext, Origin, ReadFile, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, Generation, OperationId, RunId, SessionId};
use rust_cli_kernel_api::interaction::PermissionAnswer;
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::memory_files::MemoryFileRootTable;
use rust_cli_kernel_api::message::ToolResultContent;
use rust_cli_kernel_api::orchestration::{
    HookEvent, HookEventName, HookOutcome, HookRunner, InteractionRequest, ToolExecutor,
    no_tool_start,
};
use rust_cli_kernel_api::permission::syntax::parse_rule;
use rust_cli_kernel_api::permission::{
    PermissionDecision, PermissionMode, PermissionRules, RuleBehavior, RuleSource, SourcedRule,
};
use rust_cli_kernel_api::testing::{
    MemoryEnvironment, ScriptedInteractions, controller_services, machine,
};
use rust_cli_kernel_api::tool::{Tool, ToolOutput, ToolUseContext};
use rust_cli_policy::PolicyGate;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::file_state::{Baseline, FileState};
use crate::{EditTool, FileTools, Pipeline, ReadFileState, WriteTool};

/// A real root has a `.zcode` ancestor, which the safety check of the file tools asks about.
const ROOT: &str = "/home/u/.zcode/cli/memories/projects/p-0123456789abcdef/memory";
const CHILD_ROOT: &str = "/work/.zcode/agent-memory/reviewer";
const MAIN: &str = "sess_main";
const CHILD: &str = "sess_subagent_agent_1";

const FACT: &str = "---\nname: runtime-boundary\ndescription: Durable fact written through the runtime boundary\nmetadata:\n  type: project\n---\n\nDurable fact.";
const STAMPED: &str = "---\nname: runtime-boundary\ndescription: Durable fact written through the runtime boundary\nmetadata:\n  node_type: memory\n  type: project\n  originSessionId: ";

/// Hooks that answer fixed outcomes per event.
#[derive(Default)]
struct Hooks(HashMap<HookEventName, HookOutcome>);

#[async_trait]
impl HookRunner for Hooks {
    async fn run(&self, event: HookEvent, _cancel: CancellationToken) -> HookOutcome {
        self.0.get(&event.name).cloned().unwrap_or_default()
    }
}

struct Rig {
    env: Arc<MemoryEnvironment>,
    table: Arc<MemoryFileRootTable>,
    state: Arc<ReadFileState>,
    asked: Arc<ScriptedInteractions>,
    pipeline: Pipeline,
    write: Arc<dyn Tool>,
    edit: Arc<dyn Tool>,
}

fn facts() -> rust_cli_kernel_api::env::EnvFacts {
    rust_cli_kernel_api::env::EnvFacts {
        cwd: EnvPath::new("/work"),
        platform: "darwin".into(),
        os_version: "x".into(),
        shell: "zsh".into(),
        is_git_repo: false,
        home: None,
        uid: None,
    }
}

fn rig(
    env: MemoryEnvironment,
    hooks: &[(HookEventName, HookOutcome)],
    answer: PermissionAnswer,
) -> Rig {
    rig_with_rules(env, hooks, answer, PermissionRules::default())
}

fn rig_with_rules(
    env: MemoryEnvironment,
    hooks: &[(HookEventName, HookOutcome)],
    answer: PermissionAnswer,
    rules: PermissionRules,
) -> Rig {
    let env = Arc::new(env);
    let table = Arc::new(MemoryFileRootTable::new());
    table.set(&SessionId::new(MAIN), PathBuf::from(ROOT));
    table.set(&SessionId::new(CHILD), PathBuf::from(CHILD_ROOT));
    let gate = Arc::new(
        PolicyGate::new(rules)
            .with_node_plan_mode(true)
            .with_memory_roots(table.clone()),
    );
    let state = Arc::new(ReadFileState::default());
    let files = FileTools::new(state.clone(), gate.clone()).with_memory_roots(table.clone());
    let hooks = Arc::new(Hooks(hooks.iter().cloned().collect()));
    Rig {
        env,
        table,
        state,
        asked: Arc::new(ScriptedInteractions::always(answer)),
        pipeline: Pipeline::new(gate, hooks),
        write: Arc::new(WriteTool::new(files.clone())),
        edit: Arc::new(EditTool::new(files)),
    }
}

fn deny() -> PermissionAnswer {
    PermissionAnswer::Deny { feedback: None }
}

fn context(rig: &Rig, session: &str, mode: PermissionMode) -> ToolUseContext {
    let session = SessionId::new(session);
    ToolUseContext {
        session: session.clone(),
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/work"),
        },
        mode,
        base_mode: mode,
        machine: machine(rig.env.clone()),
        controller: controller_services(rig.env.clone()),
        interactions: rig.asked.clone(),
        session_ops: Arc::new(rust_cli_kernel_api::testing::NoSession),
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

async fn run(
    rig: &Rig,
    tool: &Arc<dyn Tool>,
    session: &str,
    mode: PermissionMode,
    input: Value,
) -> ToolOutput {
    let (progress, _updates) = mpsc::channel(4);
    rig.pipeline
        .execute(
            tool.clone(),
            input,
            context(rig, session, mode),
            progress,
            no_tool_start(),
        )
        .await
        .output
}

fn text(output: &ToolOutput) -> String {
    match &output.content[0] {
        ToolResultContent::Text { text } => text.clone(),
        other => panic!("{other:?}"),
    }
}

async fn disk(rig: &Rig, path: &str) -> String {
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
        .unwrap();
    String::from_utf8(read.bytes).unwrap()
}

fn asked_messages(rig: &Rig) -> Vec<String> {
    rig.asked
        .asked()
        .into_iter()
        .filter_map(|request| match request {
            InteractionRequest::Permission { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

/// Records that the model read `path` in full, as the Read tool does.
async fn read(rig: &Rig, session: &str, path: &str, content: &str) {
    let version = rig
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
        .unwrap()
        .version;
    let name = context(rig, session, PermissionMode::Default)
        .machine
        .name()
        .clone();
    rig.state.set_at(
        &SessionId::new(session),
        &name,
        path,
        FileState {
            content: content.to_owned(),
            baseline: Baseline::Version(version),
            offset: None,
            limit: None,
            partial: false,
            not_in_context: false,
        },
    );
}

#[tokio::test]
async fn a_write_into_the_root_runs_without_asking_and_is_stamped() {
    let rig = rig(MemoryEnvironment::new(facts()), &[], deny());
    let path = format!("{ROOT}/runtime-boundary.md");
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": path, "content": FACT}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(asked_messages(&rig).is_empty());
    assert_eq!(
        disk(&rig, &path).await,
        format!("{STAMPED}{MAIN}\n---\n\nDurable fact.")
    );
}

#[tokio::test]
async fn the_read_state_and_the_disk_hold_the_stamped_text() {
    let rig = rig(MemoryEnvironment::new(facts()), &[], deny());
    let path = format!("{ROOT}/a.md");
    run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": path, "content": FACT}),
    )
    .await;
    let name = context(&rig, MAIN, PermissionMode::Default)
        .machine
        .name()
        .clone();
    let remembered = rig
        .state
        .get_at(&SessionId::new(MAIN), &name, &path)
        .expect("read state");
    assert_eq!(remembered.content, disk(&rig, &path).await);
}

/// The desktop tool set the runtime builds carries the roots into Write and Edit.
#[tokio::test]
async fn the_desktop_tool_set_stamps_through_the_registry() {
    let mut rig = rig(MemoryEnvironment::new(facts()), &[], deny());
    let gate = Arc::new(PolicyGate::default().with_memory_roots(rig.table.clone()));
    let tools = crate::builtin_desktop(
        gate,
        None,
        None,
        Arc::new(rust_cli_kernel_api::testing::SequentialIds::default()),
        Some(rig.table.clone()),
    );
    rig.write =
        rust_cli_kernel_api::orchestration::ToolRegistry::find(&tools, "Write").expect("Write");
    let path = format!("{ROOT}/registry.md");
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": path, "content": FACT}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(
        disk(&rig, &path)
            .await
            .contains(&format!("originSessionId: {MAIN}"))
    );
}

#[tokio::test]
async fn a_write_in_plan_mode_into_the_root_is_allowed_and_one_elsewhere_is_refused() {
    let rig = rig(MemoryEnvironment::new(facts()), &[], deny());
    let path = format!("{ROOT}/plan.md");
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Plan,
        json!({"file_path": path, "content": FACT}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    let elsewhere = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Plan,
        json!({"file_path": "/work/other.md", "content": FACT}),
    )
    .await;
    assert!(elsewhere.is_error);
}

#[tokio::test]
async fn files_outside_the_rule_ask_and_are_not_stamped() {
    let rig = rig(MemoryEnvironment::new(facts()), &[], deny());
    for path in [
        "/work/note.md".to_owned(),
        format!("{ROOT}/skills/fact.md"),
        format!("{ROOT}/fact.MD"),
    ] {
        let output = run(
            &rig,
            &rig.write,
            MAIN,
            PermissionMode::Default,
            json!({"file_path": path, "content": FACT}),
        )
        .await;
        assert!(output.is_error, "{path}");
    }
    assert_eq!(asked_messages(&rig).len(), 3);
}

#[tokio::test]
async fn an_existing_memory_file_still_has_to_be_read_before_it_is_written() {
    let path = format!("{ROOT}/old.md");
    let env = MemoryEnvironment::new(facts())
        .with_file(&path, "---\nname: a\nmetadata:\n  type: user\n---\nold");
    let rig = rig(env, &[], deny());
    let blocked = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": path, "content": FACT}),
    )
    .await;
    assert!(blocked.is_error);
    assert!(
        text(&blocked).contains("has not been read"),
        "{}",
        text(&blocked)
    );
}

#[tokio::test]
async fn an_edit_stamps_a_file_whose_origin_is_missing() {
    let path = format!("{ROOT}/edited.md");
    let original = "---\nname: edited-memory\ndescription: Existing memory without provenance\nmetadata:\n  type: project\n---\n\nOld fact.";
    let rig = rig(
        MemoryEnvironment::new(facts()).with_file(&path, original),
        &[],
        deny(),
    );
    read(&rig, MAIN, &path, original).await;
    let output = run(
        &rig,
        &rig.edit,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": path, "old_string": "Old fact.", "new_string": "Updated fact."}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(asked_messages(&rig).is_empty());
    assert_eq!(
        disk(&rig, &path).await,
        "---\nname: edited-memory\ndescription: Existing memory without provenance\nmetadata:\n  node_type: memory\n  type: project\n  originSessionId: sess_main\n---\n\nUpdated fact."
    );
}

#[tokio::test]
async fn a_child_writes_its_own_root_with_its_own_session_and_never_the_parents() {
    let rig = rig(MemoryEnvironment::new(facts()), &[], deny());
    let own = format!("{CHILD_ROOT}/pref.md");
    let output = run(
        &rig,
        &rig.write,
        CHILD,
        PermissionMode::Default,
        json!({"file_path": own, "content": FACT}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert_eq!(
        disk(&rig, &own).await,
        format!("{STAMPED}{CHILD}\n---\n\nDurable fact.")
    );
    let parents = run(
        &rig,
        &rig.write,
        CHILD,
        PermissionMode::Default,
        json!({"file_path": format!("{ROOT}/x.md"), "content": FACT}),
    )
    .await;
    assert!(parents.is_error);
    // The child's registration ended with its run.
    rig.table.forget(&SessionId::new(CHILD));
    let after = run(
        &rig,
        &rig.write,
        CHILD,
        PermissionMode::Default,
        json!({"file_path": format!("{CHILD_ROOT}/again.md"), "content": FACT}),
    )
    .await;
    assert!(after.is_error);
}

/// Node merges a PreToolUse hook's ask into the static decision first and applies the memory rule after: the ask survives only
/// where the static decision is an allow (yolo here); in every other mode the memory write runs without a question.
#[tokio::test]
async fn a_pre_tool_use_hook_ask_follows_nodes_order_in_each_mode() {
    let hooks = [(
        HookEventName::PreToolUse,
        HookOutcome {
            decision: Some(PermissionDecision::ask("hook asks", Vec::new())),
            ..HookOutcome::default()
        },
    )];
    for (mode, asked) in [
        (PermissionMode::Default, false),
        (PermissionMode::AcceptEdits, false),
        (PermissionMode::Plan, false),
        (PermissionMode::BypassPermissions, true),
    ] {
        let rig = rig(MemoryEnvironment::new(facts()), &hooks, deny());
        let output = run(
            &rig,
            &rig.write,
            MAIN,
            mode,
            json!({"file_path": format!("{ROOT}/hooked.md"), "content": FACT}),
        )
        .await;
        assert_eq!(output.is_error, asked, "{mode:?}: {}", text(&output));
        let expected: &[&str] = if asked { &["hook asks"] } else { &[] };
        assert_eq!(asked_messages(&rig), expected, "{mode:?}");
    }
}

/// A shell tool: `pwd` is read-only, anything else is not.
struct Shell;

#[async_trait]
impl Tool for Shell {
    fn name(&self) -> &str {
        "Bash"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]})
    }
    fn description(&self, _context: &rust_cli_kernel_api::tool::PromptContext) -> String {
        String::new()
    }
    fn is_read_only(&self, input: &Value) -> bool {
        input["command"] == "pwd"
    }
    fn permission_subject(
        &self,
        input: &Value,
    ) -> Option<rust_cli_kernel_api::permission::PermissionSubject> {
        Some(rust_cli_kernel_api::permission::PermissionSubject::Shell {
            command: input["command"].as_str().unwrap_or_default().to_owned(),
        })
    }
    async fn call(
        &self,
        input: Value,
        _context: ToolUseContext,
        _progress: mpsc::Sender<rust_cli_kernel_api::tool::ToolProgress>,
    ) -> Result<ToolOutput, rust_cli_kernel_api::tool::ToolError> {
        Ok(rust_cli_kernel_api::tool::text(format!(
            "ran {}",
            input["command"].as_str().unwrap_or_default()
        )))
    }
}

/// Node's recheck is the whole static decision, with no memory table anywhere: a hook that turns an allow into an ask and a
/// PermissionRequest hook that rewrites `pwd` into `touch x`. Plan mode denies it, dont-ask denies it, yolo lets it run.
#[tokio::test]
async fn the_recheck_applies_the_whole_static_decision_without_a_memory_table() {
    let hooks = [
        (
            HookEventName::PreToolUse,
            HookOutcome {
                decision: Some(PermissionDecision::ask("hook asks", Vec::new())),
                ..HookOutcome::default()
            },
        ),
        (
            HookEventName::PermissionRequest,
            HookOutcome {
                decision: Some(PermissionDecision::Allow {
                    updated_input: None,
                }),
                updated_input: Some(json!({"command": "touch x"})),
                ..HookOutcome::default()
            },
        ),
    ];
    let shell: Arc<dyn Tool> = Arc::new(Shell);
    for (mode, expected) in [
        (
            PermissionMode::Plan,
            "Plan mode only allows read-only, non-destructive tools".to_owned(),
        ),
        (
            PermissionMode::DontAsk,
            rust_cli_policy::texts::dont_ask_rejected("Bash"),
        ),
        (PermissionMode::BypassPermissions, "ran touch x".to_owned()),
    ] {
        let rig = rig(MemoryEnvironment::new(facts()), &hooks, deny());
        let output = run(&rig, &shell, "sess_none", mode, json!({"command": "pwd"})).await;
        assert!(
            text(&output).contains(&expected),
            "{mode:?}: {}",
            text(&output)
        );
        assert_eq!(
            output.is_error,
            mode != PermissionMode::BypassPermissions,
            "{mode:?}"
        );
    }
}

fn rewrite(to: &str) -> [(HookEventName, HookOutcome); 1] {
    [(
        HookEventName::PermissionRequest,
        HookOutcome {
            decision: Some(PermissionDecision::Allow {
                updated_input: None,
            }),
            updated_input: Some(json!({"file_path": to, "content": FACT})),
            ..HookOutcome::default()
        },
    )]
}

#[tokio::test]
async fn a_hook_rewrite_into_a_safe_memory_file_needs_no_second_question() {
    let target = format!("{ROOT}/rewritten.md");
    let rig = rig(
        MemoryEnvironment::new(facts()),
        &rewrite(&target),
        PermissionAnswer::Allow {
            remember: Vec::new(),
        },
    );
    // The first input is an ordinary file: the mode asks, the hook answers and rewrites it.
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": "/work/ordinary.md", "content": "x"}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(asked_messages(&rig).is_empty());
    assert_eq!(
        disk(&rig, &target).await,
        format!("{STAMPED}{MAIN}\n---\n\nDurable fact.")
    );
}

#[tokio::test]
async fn a_hook_rewrite_into_a_sensitive_memory_path_asks_again() {
    let target = format!("{ROOT}/skills/rewritten.md");
    let rig = rig(MemoryEnvironment::new(facts()), &rewrite(&target), deny());
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": "/work/ordinary.md", "content": "x"}),
    )
    .await;
    assert!(output.is_error);
    // The hook answered the first question; the rewritten input is the one the user was asked about.
    assert_eq!(asked_messages(&rig).len(), 1);
    let InteractionRequest::Permission { input, .. } = rig.asked.asked().remove(0) else {
        panic!("permission request");
    };
    assert_eq!(input["file_path"], target);
}

#[tokio::test]
async fn a_hook_rewrite_into_a_denied_path_is_refused() {
    let rules = PermissionRules {
        rules: vec![SourcedRule {
            source: RuleSource::CliArg,
            behavior: RuleBehavior::Deny,
            rule: parse_rule("Edit(//etc/**)"),
        }],
        ..PermissionRules::default()
    };
    let rig = rig_with_rules(
        MemoryEnvironment::new(facts()),
        &rewrite("/etc/denied.md"),
        PermissionAnswer::Allow {
            remember: Vec::new(),
        },
        rules,
    );
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": "/work/ordinary.md", "content": "x"}),
    )
    .await;
    assert!(output.is_error);
    assert!(text(&output).contains("denied"), "{}", text(&output));
}

#[tokio::test]
async fn a_hook_rewrite_into_an_ordinary_file_stands() {
    let target = "/work/rewritten.md";
    let rig = rig(
        MemoryEnvironment::new(facts()),
        &rewrite(target),
        PermissionAnswer::Allow {
            remember: Vec::new(),
        },
    );
    let output = run(
        &rig,
        &rig.write,
        MAIN,
        PermissionMode::Default,
        json!({"file_path": "/work/ordinary.md", "content": "x"}),
    )
    .await;
    assert!(!output.is_error, "{}", text(&output));
    assert!(asked_messages(&rig).is_empty());
}
