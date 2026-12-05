//! Ported from `amend-workflow-permission.test.ts` and the amend cases of `amend-workflow-tool.test.ts` that the source
//! and refusal paths of this PR cover (specs/fork-rust-workflow-engine.md, 9.43). The concurrency-only route is tested
//! from 9.52 on (retune in place, its refusals, and the fallback to a revision). Not ported here: the subagent model,
//! script-named models and the GUI settings window (divergences 456 to 459).
//! These run the tool's `validate_input`, `check_permissions` and `call` directly, in the executor's order.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_kernel_api::ids::{SessionId, WorkflowRunId};
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::permission::PermissionDecision;
use rust_cli_kernel_api::testing::OpsOverride;
use rust_cli_kernel_api::tool::{Tool, ToolError, ToolOutput, ToolUseContext, Validation};
use rust_cli_kernel_api::workflow_analysis::{
    WorkflowAnalysis, WorkflowAnalysisError, WorkflowAnalyzer, WorkflowDiagnostic,
};
use rust_cli_kernel_api::workflow_run::{
    AmendRefusalReason, AmendRequest, AmendResult, DynamicWorkflowRunError, DynamicWorkflowRunPort,
    DynamicWorkflowRunSessions, RetuneOutcome, RetuneRefusal, RetuneRequest,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::test_more::{Ctx, output_text};

/// The checker: a script containing `BROKEN` has one error on line 1 column 7; `FAIL` makes the check itself fail.
#[derive(Default)]
struct Checker;

#[async_trait]
impl WorkflowAnalyzer for Checker {
    async fn analyze(&self, script: &str) -> Result<WorkflowAnalysis, WorkflowAnalysisError> {
        if script.contains("FAIL") {
            return Err(WorkflowAnalysisError {
                message: "the helper is not running".to_owned(),
            });
        }
        if script.contains("BROKEN") {
            return Ok(WorkflowAnalysis {
                model_references: Vec::new(),
                display: None,
                ok: false,
                diagnostics: vec![WorkflowDiagnostic {
                    code: 2322,
                    line: 1,
                    column: 7,
                    message: "Type 'string' is not assignable to type 'number'.".to_owned(),
                }],
            });
        }
        Ok(WorkflowAnalysis {
            model_references: script_models(script),
            display: None,
            ok: true,
            diagnostics: Vec::new(),
        })
    }
}

/// 9.63: a line `// model: NAME` stands for a persona that names the model NAME (Node `modelReferences`).
fn script_models(script: &str) -> Vec<rust_cli_kernel_api::workflow_analysis::ModelReference> {
    script
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            line.trim().strip_prefix("// model: ").map(|name| {
                rust_cli_kernel_api::workflow_analysis::ModelReference {
                    name: name.trim().to_owned(),
                    line: index as i64 + 1,
                    column: 4,
                }
            })
        })
        .collect()
}

/// 9.63: the fixture's catalog, two DeepSeek models with no levels.
struct Catalog;

#[async_trait]
impl rust_cli_kernel_api::provider::ModelDirectory for Catalog {
    async fn catalog(&self) -> rust_cli_kernel_api::provider::ModelCatalog {
        let model = |name: &str| rust_cli_kernel_api::provider::CatalogModel {
            provider: "deepseek".to_owned(),
            provider_name: "DeepSeek".to_owned(),
            model: name.to_owned(),
            protocol: rust_cli_kernel_api::provider::WireProtocol::AnthropicMessages,
            reasoning_levels: Vec::new(),
            default_reasoning_level: None,
            context_window: 1,
            max_output_tokens: 1,
            capabilities: Default::default(),
            connection: None,
            host: None,
        };
        rust_cli_kernel_api::provider::ModelCatalog {
            revision: 1,
            models: vec![model("deepseek-v4-flash"), model("deepseek-v4-pro")],
            default: None,
        }
    }
}

/// 9.63 review: the fixture's catalog on its first read, then empty (a catalog that changes while the window waits).
struct FirstReadOnly(std::sync::atomic::AtomicUsize);

#[async_trait]
impl rust_cli_kernel_api::provider::ModelDirectory for FirstReadOnly {
    async fn catalog(&self) -> rust_cli_kernel_api::provider::ModelCatalog {
        let mut catalog = Catalog.catalog().await;
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            catalog.models.clear();
        }
        catalog
    }
}

/// `harness` with the fixture's catalog wired, over a predecessor whose detail is `detail`.
fn with_catalog(
    detail: Value,
) -> (
    AmendWorkflowTool,
    ToolUseContext,
    tempfile::TempDir,
    Arc<FakeRun>,
) {
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(detail),
        Some(CLEAN),
    );
    let (tool, ctx, guard) = harness(port.clone());
    let models = Arc::new(rust_cli_kernel_api::provider::LateModelDirectory::default());
    assert!(models.set(Arc::new(Catalog)));
    (tool.with_models(models), ctx, guard, port)
}

/// Node's executor order with the validation first, as the real pipeline runs it.
async fn validated_run(
    tool: &AmendWorkflowTool,
    input: Value,
    ctx: ToolUseContext,
) -> Result<ToolOutput, ToolError> {
    match tool.validate_input(&input, &ctx).await {
        Validation::Ok => {}
        Validation::Invalid { message, .. } => return Err(failed(message)),
    }
    run(tool, input, ctx).await
}

/// The amend the port answers, and the requests it received.
#[derive(Clone)]
enum Answer {
    Started { superseded: Option<&'static str> },
    Refused(AmendRefusalReason),
}

/// A run port that records each amend and reads the predecessor's stored script (`stored`).
struct FakeRun {
    amends: Mutex<Vec<AmendRequest>>,
    answer: Answer,
    stored: Option<String>,
    default_concurrency: Option<usize>,
    /// The stored-script read fails (a wiring or journal fault, not "no stored script").
    read_fails: bool,
    /// The retune answer; `None` is the port's unsupported default.
    retune: Option<RetuneOutcome>,
    retunes: Mutex<Vec<RetuneRequest>>,
    /// The run's detail (`get_run_detail`); `None` is a run this session does not hold.
    detail: Option<Value>,
    /// The detail read is an optional member this host does not answer (`unsupported`).
    detail_unsupported: bool,
}

impl FakeRun {
    fn new(answer: Answer, stored: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            amends: Mutex::new(Vec::new()),
            answer,
            stored: stored.map(str::to_owned),
            default_concurrency: Some(4),
            read_fails: false,
            retune: None,
            retunes: Mutex::new(Vec::new()),
            detail: None,
            detail_unsupported: false,
        })
    }

    fn with_failing_read(answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            amends: Mutex::new(Vec::new()),
            answer,
            stored: None,
            default_concurrency: Some(4),
            read_fails: true,
            retune: None,
            retunes: Mutex::new(Vec::new()),
            detail: None,
            detail_unsupported: false,
        })
    }

    /// A port whose retune is not live and whose detail read is unsupported on this host.
    fn with_unsupported_detail(outcome: RetuneOutcome) -> Arc<Self> {
        Arc::new(Self {
            amends: Mutex::new(Vec::new()),
            answer: Answer::Started { superseded: None },
            stored: Some(CLEAN.to_owned()),
            default_concurrency: Some(4),
            read_fails: false,
            retune: Some(outcome),
            retunes: Mutex::new(Vec::new()),
            detail: None,
            detail_unsupported: true,
        })
    }

    /// A port whose retune answers `outcome` and whose run detail is `detail`; its amend starts `run-2` over `run-1`.
    fn with_retune(
        outcome: RetuneOutcome,
        detail: Option<Value>,
        stored: Option<&str>,
    ) -> Arc<Self> {
        Arc::new(Self {
            amends: Mutex::new(Vec::new()),
            answer: Answer::Started {
                superseded: Some("run-1"),
            },
            stored: stored.map(str::to_owned),
            default_concurrency: Some(4),
            read_fails: false,
            retune: Some(outcome),
            retunes: Mutex::new(Vec::new()),
            detail,
            detail_unsupported: false,
        })
    }

    fn amends(&self) -> Vec<AmendRequest> {
        self.amends.lock().unwrap().clone()
    }

    fn retunes(&self) -> Vec<RetuneRequest> {
        self.retunes.lock().unwrap().clone()
    }
}

#[async_trait]
impl DynamicWorkflowRunPort for FakeRun {
    fn default_concurrency(&self) -> Option<usize> {
        self.default_concurrency
    }

    async fn amend(&self, request: AmendRequest) -> Result<AmendResult, DynamicWorkflowRunError> {
        self.amends.lock().unwrap().push(request);
        Ok(match &self.answer {
            Answer::Started { superseded } => AmendResult::Started {
                run_id: WorkflowRunId::new("run-2"),
                superseded_run_id: superseded.map(WorkflowRunId::new),
            },
            Answer::Refused(reason) => AmendResult::Refused(*reason),
        })
    }

    async fn get_script(
        &self,
        _run_id: &WorkflowRunId,
    ) -> Result<Option<String>, DynamicWorkflowRunError> {
        if self.read_fails {
            return Err(DynamicWorkflowRunError::new("the journal is busy"));
        }
        Ok(self.stored.clone())
    }

    async fn retune_concurrency(
        &self,
        request: RetuneRequest,
    ) -> Result<RetuneOutcome, DynamicWorkflowRunError> {
        self.retunes.lock().unwrap().push(request);
        match self.retune {
            Some(outcome) => Ok(outcome),
            None => Err(DynamicWorkflowRunError::unsupported("retuneConcurrency")),
        }
    }

    async fn get_run_detail(
        &self,
        _run_id: &WorkflowRunId,
    ) -> Result<Option<Value>, DynamicWorkflowRunError> {
        if self.detail_unsupported {
            return Err(DynamicWorkflowRunError::unsupported("getRunDetail"));
        }
        Ok(self.detail.clone())
    }
}

/// A session whose history shows the dynamic-workflows Skill loaded (the gate reads it).
struct History(Vec<Message>);

#[async_trait]
impl OpsOverride for History {
    async fn conversation(&self) -> Option<Vec<Message>> {
        Some(self.0.clone())
    }
}

fn loaded_skill() -> Vec<Message> {
    vec![
        serde_json::from_value(json!({
            "type": "assistant",
            "id": "msg_skill",
            "content": [{"type": "tool_use", "id": "toolu_skill", "name": "Skill",
                         "input": {"skill": "dynamic-workflows"}}],
            "model": "test-model"
        }))
        .expect("assistant message"),
        serde_json::from_value(json!({
            "type": "user",
            "id": "msg_result",
            "content": [{"type": "tool_result", "tool_use_id": "toolu_skill",
                         "content": [{"type": "text", "text": "skill body"}]}],
            "origin": {"kind": "tool_result", "assistant": "msg_skill"}
        }))
        .expect("user message"),
    ]
}

struct OneSession(Arc<dyn DynamicWorkflowRunPort>);

impl DynamicWorkflowRunSessions for OneSession {
    fn for_session(&self, _session: &SessionId) -> Arc<dyn DynamicWorkflowRunPort> {
        self.0.clone()
    }
}

const CLEAN: &str =
    "interface R { done: boolean }\nconst r = await agent(\"a\").ask<R>(\"do\");\nreturn r.done;";
const REVISED: &str = "interface R { done: boolean }\nconst r = await agent(\"b\").ask<R>(\"again\");\nreturn r.done;";

/// A tool over `port`, with a project directory under a temp root, and a call context in that directory.
fn harness(port: Arc<FakeRun>) -> (AmendWorkflowTool, ToolUseContext, tempfile::TempDir) {
    let guard = tempfile::TempDir::new().expect("tempdir");
    let cwd = guard.path().join("project");
    rust_cli_fs::ensure_dir(&cwd).expect("project dir");
    let sessions: Arc<dyn DynamicWorkflowRunSessions> = Arc::new(OneSession(port));
    let tool = AmendWorkflowTool::new(
        Arc::new(Checker),
        Some(sessions),
        crate::test_more::NodeShapedIds::shared(),
    );
    let mut ctx = Ctx::with_ops(Arc::new(History(loaded_skill()))).build();
    ctx.workspace.root = rust_cli_kernel_api::env::EnvPath::new(cwd.display().to_string());
    ctx.session = SessionId::new("ses_p");
    (tool, ctx, guard)
}

/// The executor's order: the permission decision reads and checks the revision, then the call runs. A call with no
/// decision for a script that checks is refused (CreateWorkflow's rule), so every test goes through the decision.
async fn run(
    tool: &AmendWorkflowTool,
    input: Value,
    ctx: ToolUseContext,
) -> Result<ToolOutput, ToolError> {
    let _decision = tool.check_permissions(&input, &ctx).await;
    let (tx, _rx) = mpsc::channel(4);
    tool.call(input, ctx, tx).await
}

#[tokio::test]
async fn an_amend_with_a_script_stops_the_predecessor_and_reports_the_successor() {
    let port = FakeRun::new(
        Answer::Started {
            superseded: Some("run-1"),
        },
        None,
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let decision = tool.check_permissions(&input, &ctx).await;
    assert!(
        matches!(decision, PermissionDecision::Ask { .. }),
        "a revision that checks asks, always: {decision:?}"
    );
    let output = run(&tool, input, ctx).await.expect("the amend starts");
    let text = output_text(&output);

    let amends = port.amends();
    assert_eq!(amends.len(), 1, "one amend reaches the port");
    assert_eq!(amends[0].predecessor_run_id, WorkflowRunId::new("run-1"));
    assert_eq!(amends[0].script_text, REVISED);
    assert_eq!(amends[0].parent_session_id, Some(SessionId::new("ses_p")));
    assert!(text.contains("Run run-1 was still running"), "{text}");
    assert!(
        text.contains("it has been stopped and superseded"),
        "{text}"
    );
    assert!(
        text.contains("started in the background as run run-2"),
        "{text}"
    );
    assert!(text.contains("you will be notified"), "{text}");
    // Upstream 4.1.2: no TaskOutput, and ending the turn is the way to wait.
    assert!(
        text.contains(
            "Do not poll it; continue with other work, or end your turn if the user asked you to wait."
        ),
        "{text}"
    );
    assert!(!text.contains("TaskOutput"), "{text}");
    // Node's display field set is frozen and parsed strictly: the run id is in the text, not on the card.
    assert_eq!(output.display["kind"], "create_workflow");
    assert_eq!(output.display["ok"], json!(true));
    assert!(output.display.get("backgroundTaskId").is_none());
    assert!(output.display.get("status").is_none());
}

#[tokio::test]
async fn a_settled_predecessor_is_named_as_imported_and_nothing_is_superseded() {
    let port = FakeRun::new(Answer::Started { superseded: None }, None);
    let (tool, ctx, _guard) = harness(port.clone());
    let output = run(&tool, json!({"run_id": "run-1", "script": REVISED}), ctx)
        .await
        .expect("the amend starts");
    let text = output_text(&output);
    assert!(
        text.contains("Run run-1 had already settled; its finished work is imported as cache."),
        "{text}"
    );
    assert!(!text.contains("superseded"), "{text}");
}

#[tokio::test]
async fn a_revision_that_does_not_check_is_reported_and_stops_nothing() {
    let port = FakeRun::new(Answer::Started { superseded: None }, None);
    let (tool, ctx, _guard) = harness(port.clone());
    let input = json!({"run_id": "run-1", "script": format!("{REVISED}\nBROKEN")});
    let decision = tool.check_permissions(&input, &ctx).await;
    assert!(
        matches!(decision, PermissionDecision::Allow { .. }),
        "a revision that does not check is not asked about: {decision:?}"
    );
    let output = run(&tool, input, ctx)
        .await
        .expect("the call answers with diagnostics");
    let text = output_text(&output);
    assert!(
        text.contains("The revised workflow script has errors:"),
        "{text}"
    );
    assert!(text.contains("L1:C7 Type 'string'"), "{text}");
    assert!(text.contains("Run run-1 was not touched."), "{text}");
    assert_eq!(output.display["ok"], json!(false));
    assert_eq!(output.display["kind"], "create_workflow");
    assert_eq!(output.display["errorCount"], json!(1));
    assert!(port.amends().is_empty(), "nothing is stopped or started");
}

#[tokio::test]
async fn an_omitted_script_keeps_the_predecessors_and_says_it_is_unchanged() {
    let port = FakeRun::new(
        Answer::Started {
            superseded: Some("run-1"),
        },
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let output = run(&tool, json!({"run_id": "run-1", "name": "again"}), ctx)
        .await
        .expect("the amend starts");
    let text = output_text(&output);
    let amends = port.amends();
    assert_eq!(
        amends[0].script_text, CLEAN,
        "the predecessor's script runs"
    );
    assert_eq!(amends[0].name.as_deref(), Some("again"));
    assert!(
        text.contains("The script of run run-1 started unchanged in the background as run run-2."),
        "{text}"
    );
}

#[tokio::test]
async fn an_omitted_script_with_no_stored_script_is_refused_before_anything_is_stopped() {
    let port = FakeRun::new(Answer::Started { superseded: None }, None);
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1"}), ctx)
        .await
        .expect_err("there is nothing to keep");
    let message = format!("{error:?}");
    assert!(
        message.contains("workflow_amend_script_unavailable"),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn a_refused_amend_is_a_failure_with_its_refusal_text_and_changes_nothing() {
    let port = FakeRun::new(Answer::Refused(AmendRefusalReason::MissingBoundaries), None);
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "script": REVISED}), ctx)
        .await
        .expect_err("a refusal is a failure");
    let message = format!("{error:?}");
    assert!(
        message.contains("workflow_amend_missing_boundaries"),
        "{message}"
    );
    assert!(
        message.contains("Nothing was stopped or created."),
        "{message}"
    );
    assert_eq!(port.amends().len(), 1, "the port answered the refusal");
}

#[tokio::test]
async fn an_unknown_predecessor_is_refused_with_the_run_not_found_text() {
    let port = FakeRun::new(Answer::Refused(AmendRefusalReason::RunNotFound), None);
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-404", "script": REVISED}), ctx)
        .await
        .expect_err("an unknown run is a failure");
    let message = format!("{error:?}");
    assert!(message.contains("run_not_found"), "{message}");
    assert!(
        message.contains("Nothing was stopped or created"),
        "{message}"
    );
}

#[tokio::test]
async fn a_path_source_is_read_from_its_file_and_the_file_is_the_run_script_path() {
    let port = FakeRun::new(
        Answer::Started {
            superseded: Some("run-1"),
        },
        None,
    );
    let (tool, ctx, guard) = harness(port.clone());
    let file = guard.path().join("project").join("flow.ts");
    rust_cli_fs::write_text(&file, REVISED).expect("the script file");
    run(&tool, json!({"run_id": "run-1", "path": "flow.ts"}), ctx)
        .await
        .expect("the amend starts");
    let amends = port.amends();
    assert_eq!(amends[0].script_text, REVISED);
    assert_eq!(
        amends[0].script_path.as_deref(),
        Some(file.display().to_string().as_str()),
        "the revision records the file it came from"
    );
}

#[tokio::test]
async fn an_inline_revision_records_the_draft_it_wrote_as_its_script_path() {
    let port = FakeRun::new(Answer::Started { superseded: None }, None);
    let (tool, ctx, _guard) = harness(port.clone());
    run(&tool, json!({"run_id": "run-1", "script": REVISED}), ctx)
        .await
        .expect("the amend starts");
    let path = port.amends()[0].script_path.clone().expect("a draft path");
    assert!(path.contains(".zcode/workflow-drafts"), "{path}");
}

#[tokio::test]
async fn a_number_limit_reaches_the_port_and_null_is_the_default() {
    let port = FakeRun::new(Answer::Started { superseded: None }, None);
    let (tool, ctx, _guard) = harness(port.clone());
    run(
        &tool,
        json!({"run_id": "run-1", "script": REVISED, "max_concurrency": 3}),
        ctx,
    )
    .await
    .expect("the amend starts");
    let (tool2, ctx2, _guard2) = harness(port.clone());
    run(
        &tool2,
        json!({"run_id": "run-1", "script": REVISED, "max_concurrency": null}),
        ctx2,
    )
    .await
    .expect("the amend starts");
    let amends = port.amends();
    assert_eq!(amends[0].max_concurrency, Some(3.0));
    assert_eq!(
        amends[1].max_concurrency,
        Some(4.0),
        "null is the port's default"
    );
}

#[tokio::test]
async fn a_concurrency_only_call_is_valid_and_asks_for_nothing() {
    let port = FakeRun::new(Answer::Started { superseded: None }, Some(CLEAN));
    let (tool, ctx, _guard) = harness(port.clone());
    let input = json!({"run_id": "run-1", "max_concurrency": 5});
    assert!(matches!(
        tool.validate_input(&input, &ctx).await,
        Validation::Ok
    ));
    let decision = tool.check_permissions(&input, &ctx).await;
    assert!(
        matches!(decision, PermissionDecision::Allow { .. }),
        "a retune has no script to approve, for any owner: {decision:?}"
    );
}

#[tokio::test]
async fn a_concurrency_only_call_retunes_the_live_run_in_place_with_node_text() {
    let port = FakeRun::with_retune(
        RetuneOutcome::Retuned {
            previous: 4.0,
            max_concurrency: 6.0,
            default_concurrency: 4.0,
        },
        None,
        None,
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let output = run(&tool, json!({"run_id": "run-1", "max_concurrency": 6}), ctx)
        .await
        .expect("the retune applies");
    assert_eq!(
        output_text(&output),
        "Applied to the running run run-1; at most 6 subagents run at once. Run run-1 keeps running under it: nothing was stopped and no new run was started."
    );
    assert!(port.amends().is_empty(), "no successor is started");
    assert_eq!(
        port.retunes(),
        vec![RetuneRequest {
            run_id: WorkflowRunId::new("run-1"),
            max_concurrency: Some(6.0),
        }]
    );
    assert_eq!(output.display["retuned"]["maxConcurrency"], json!(6.0));
    assert_eq!(output.display["retuned"]["previous"], json!(4.0));
    assert_eq!(output.display["retuned"]["defaultConcurrency"], json!(4.0));
    assert!(
        output.display.get("status").is_none(),
        "no backgrounded status"
    );
}

#[tokio::test]
async fn a_retune_to_null_is_the_default_and_says_so() {
    let port = FakeRun::with_retune(
        RetuneOutcome::Retuned {
            previous: 6.0,
            max_concurrency: 4.0,
            default_concurrency: 4.0,
        },
        None,
        None,
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let output = run(
        &tool,
        json!({"run_id": "run-1", "max_concurrency": null}),
        ctx,
    )
    .await
    .expect("the retune to the default applies");
    assert!(
        output_text(&output).contains("at most 4 subagents run at once (the default)"),
        "{}",
        output_text(&output)
    );
    assert_eq!(
        port.retunes()[0].max_concurrency,
        None,
        "null is the default"
    );
}

#[tokio::test]
async fn a_retune_to_one_subagent_uses_the_singular_text() {
    let port = FakeRun::with_retune(
        RetuneOutcome::Retuned {
            previous: 4.0,
            max_concurrency: 1.0,
            default_concurrency: 4.0,
        },
        None,
        None,
    );
    let (tool, ctx, _guard) = harness(port);
    let output = run(&tool, json!({"run_id": "run-1", "max_concurrency": 1}), ctx)
        .await
        .expect("the retune applies");
    assert!(
        output_text(&output).contains("at most 1 subagent runs at once."),
        "{}",
        output_text(&output)
    );
}

#[tokio::test]
async fn a_retune_to_the_limit_in_force_is_refused_with_node_text_and_changes_nothing() {
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::Unchanged { current: 4.0 }),
        None,
        None,
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 4}), ctx)
        .await
        .expect_err("an unchanged limit is refused");
    let ToolError::Failed { message } = error else {
        panic!("a failure: {error:?}");
    };
    assert_eq!(
        message,
        "workflow_retune_unchanged: run run-1 already runs at the default parallelism (at most 4 subagents at once), so there is nothing to change. Nothing was stopped, created or changed — pass a different `max_concurrency`, or a revised script if you meant to amend the run."
    );
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn a_retune_of_a_run_that_is_not_live_and_not_owned_is_not_retunable_or_settled() {
    let other_live = json!({"runId": "run-1", "ownedByThisSession": false, "status": "running"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(other_live),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("another session's live run is not retuned");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert!(
        message.starts_with(
            "workflow_run_not_retunable: run run-1 is not being executed by this agent"
        ),
        "{message}"
    );
    assert!(port.amends().is_empty());

    let settled = json!({"runId": "run-1", "ownedByThisSession": false, "status": "completed"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(settled),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("a settled run is not retuned");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert!(
        message.starts_with("workflow_run_settled: run run-1 settled before the new parallelism limit could take hold"),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn a_user_stopped_run_that_settled_in_the_race_is_not_amended_by_the_fallback() {
    let stopped = json!({"runId": "run-1", "ownedByThisSession": true, "status": "stopped", "stopReason": "user"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(stopped),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("a user stop is not revised by a retune");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert!(message.starts_with("workflow_run_settled:"), "{message}");
    assert!(port.amends().is_empty());
}

/// The retry the refusal names is a call with `name` set: it takes the revision route with the run's own script (asks),
/// not the retune route again, so the refusal is not a loop.
#[tokio::test]
async fn the_retry_a_refusal_names_takes_the_revision_route_not_the_retune() {
    let settled = json!({"runId": "run-1", "ownedByThisSession": false, "status": "completed"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(settled),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("a settled run is refused");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert!(message.contains("with `name` set"), "{message}");
    let (tool, ctx, _guard) = harness(port.clone());
    let retry = json!({"run_id": "run-1", "max_concurrency": 5, "name": "again"});
    let decision = tool.check_permissions(&retry, &ctx).await;
    assert!(
        matches!(decision, PermissionDecision::Ask { .. }),
        "a revision of the run's own script asks: {decision:?}"
    );
    assert_eq!(port.retunes().len(), 1, "the retry does not retune again");
}

#[tokio::test]
async fn an_unreadable_run_detail_on_a_not_live_retune_says_so_and_changes_nothing() {
    let port = FakeRun::with_unsupported_detail(RetuneOutcome::Refused(RetuneRefusal::NotLive));
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("an unreadable detail is refused");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert_eq!(
        message,
        "workflow_retune_unavailable: this host cannot read run run-1's state, so the run's parallelism is not changed. Nothing was stopped, created or changed."
    );
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn a_retune_of_an_unknown_run_is_refused_with_the_run_not_found_text() {
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        None,
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-9", "max_concurrency": 5}), ctx)
        .await
        .expect_err("an unknown run is refused");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert!(
        message.starts_with("run_not_found: no workflow run with ID run-9"),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn a_retune_race_with_an_owned_live_run_becomes_an_amendment_without_a_window() {
    let owned_running = json!({"runId": "run-1", "ownedByThisSession": true, "status": "running"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(owned_running),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let input = json!({"run_id": "run-1", "max_concurrency": 5});
    let decision = tool.check_permissions(&input, &ctx).await;
    assert!(
        matches!(decision, PermissionDecision::Allow { .. }),
        "{decision:?}"
    );
    let (tx, _rx) = mpsc::channel(4);
    let output = tool
        .call(input, ctx, tx)
        .await
        .expect("the fallback amends the settled run");
    let amends = port.amends();
    assert_eq!(amends.len(), 1, "one successor starts");
    assert_eq!(
        amends[0].script_text, CLEAN,
        "the predecessor's script is kept"
    );
    assert_eq!(amends[0].max_concurrency, Some(5.0));
    assert_eq!(port.retunes().len(), 1, "the retune was tried first");
    assert!(output_text(&output).contains("started unchanged in the background as run run-2"));
}

#[tokio::test]
async fn a_host_without_a_retune_answers_the_retune_unavailable_text() {
    let port = FakeRun::new(Answer::Started { superseded: None }, Some(CLEAN));
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("an unsupported retune is refused");
    let ToolError::Failed { message } = error else {
        panic!("a failure");
    };
    assert!(
        message.starts_with("workflow_retune_unavailable:"),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn both_a_script_and_a_path_are_refused_and_a_subagent_model_is_refused() {
    let port = FakeRun::new(Answer::Started { superseded: None }, Some(CLEAN));
    let (tool, ctx, _guard) = harness(port);
    let both = tool
        .validate_input(
            &json!({"run_id": "run-1", "script": CLEAN, "path": "a.ts"}),
            &ctx,
        )
        .await;
    assert!(
        matches!(both, Validation::Invalid { .. }),
        "two sources are ambiguous"
    );
    let model = tool
        .validate_input(
            &json!({"run_id": "run-1", "script": CLEAN, "subagent_model": "x/y"}),
            &ctx,
        )
        .await;
    let Validation::Invalid { message, .. } = model else {
        panic!("this host cannot choose a subagent model");
    };
    assert!(
        message.contains("cannot choose a subagent model"),
        "{message}"
    );
}

#[tokio::test]
async fn an_inherited_script_still_needs_a_confirmation_before_the_call() {
    // The approval is missing (evicted, or the call came without its decision): nothing may stop the live run.
    let port = FakeRun::new(
        Answer::Started {
            superseded: Some("run-1"),
        },
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let (tx, _rx) = mpsc::channel(4);
    let error = tool
        .call(json!({"run_id": "run-1"}), ctx, tx)
        .await
        .expect_err("an approval-less inherited revision is refused");
    assert!(
        format!("{error:?}").contains("no confirmation"),
        "{error:?}"
    );
    assert!(port.amends().is_empty(), "nothing is stopped");
}

#[tokio::test]
async fn a_limit_that_is_not_a_whole_number_is_described_as_such() {
    let port = FakeRun::new(Answer::Started { superseded: None }, Some(CLEAN));
    let (tool, ctx, _guard) = harness(port);
    for bad in [json!(2.5), json!("3")] {
        let validation = tool
            .validate_input(&json!({"run_id": "run-1", "max_concurrency": bad}), &ctx)
            .await;
        let Validation::Invalid { message, .. } = validation else {
            panic!("a limit that is not a whole number is refused");
        };
        assert!(message.contains("integer"), "{message}");
        assert!(!message.contains("greater than 0"), "{message}");
    }
}

#[tokio::test]
async fn a_read_failure_of_the_stored_script_is_reported_as_the_failure_it_is() {
    let port = FakeRun::with_failing_read(Answer::Started { superseded: None });
    let (tool, ctx, _guard) = harness(port.clone());
    let error = run(&tool, json!({"run_id": "run-1"}), ctx)
        .await
        .expect_err("the read failed");
    let message = format!("{error:?}");
    assert!(message.contains("the journal is busy"), "{message}");
    assert!(!message.contains("has no stored script"), "{message}");
    assert!(port.amends().is_empty());
}

#[tokio::test]
async fn a_script_file_that_declares_arguments_is_amended_without_validating_them() {
    // Node strips the block and ignores its declarations on the amend path: revisions carry no arguments.
    let port = FakeRun::new(
        Answer::Started {
            superseded: Some("run-1"),
        },
        None,
    );
    let (tool, ctx, guard) = harness(port.clone());
    let file = guard.path().join("project").join("flow.ts");
    rust_cli_fs::write_text(
        &file,
        "/* zcode-workflow\ndescription: a\nargs:\n  n:\n    type: number\n*/\nreturn 1;",
    )
    .expect("the script file");
    run(&tool, json!({"run_id": "run-1", "path": "flow.ts"}), ctx)
        .await
        .expect("the required argument is not the amend's to validate");
    let amends = port.amends();
    assert_eq!(amends[0].script_text, "return 1;", "the block is stripped");
}

#[tokio::test]
async fn an_amend_without_a_loaded_skill_is_refused_when_it_carries_a_script() {
    let port = FakeRun::new(Answer::Started { superseded: None }, Some(CLEAN));
    let guard = tempfile::TempDir::new().expect("tempdir");
    let sessions: Arc<dyn DynamicWorkflowRunSessions> = Arc::new(OneSession(port.clone()));
    let tool = AmendWorkflowTool::new(
        Arc::new(Checker),
        Some(sessions),
        crate::test_more::NodeShapedIds::shared(),
    );
    let mut ctx = Ctx::with_ops(Arc::new(History(Vec::new()))).build();
    ctx.workspace.root = rust_cli_kernel_api::env::EnvPath::new(guard.path().display().to_string());
    let validation = tool
        .validate_input(&json!({"run_id": "run-1", "script": CLEAN}), &ctx)
        .await;
    assert!(matches!(
        validation,
        Validation::Invalid {
            error_code: Some(428),
            ..
        }
    ));
    let inherited = tool.validate_input(&json!({"run_id": "run-1"}), &ctx).await;
    assert!(
        matches!(inherited, Validation::Ok),
        "a settings-only call reuses the script and needs no skill"
    );
}

#[tokio::test]
async fn a_revision_of_this_sessions_own_run_skips_the_window_and_others_still_ask() {
    // Node `rule.session.workflowOwner`: a run this session started, not stopped by the user, opens no window.
    let cases = [
        (
            json!({"runId": "run-1", "ownedByThisSession": true, "status": "running"}),
            true,
        ),
        (
            json!({"runId": "run-1", "ownedByThisSession": false, "status": "running"}),
            false,
        ),
        (
            json!({"runId": "run-1", "ownedByThisSession": true, "status": "stopped", "stopReason": "user"}),
            false,
        ),
        (
            json!({"runId": "run-1", "ownedByThisSession": true, "status": "stopped", "stopReason": "superseded"}),
            true,
        ),
    ];
    for (detail, allowed) in cases {
        let port = FakeRun::with_retune(
            RetuneOutcome::Refused(RetuneRefusal::NotLive),
            Some(detail.clone()),
            Some(CLEAN),
        );
        let (tool, ctx, _guard) = harness(port);
        let input = json!({"run_id": "run-1", "script": REVISED});
        let decision = tool.check_permissions(&input, &ctx).await;
        assert_eq!(
            matches!(decision, PermissionDecision::Allow { .. }),
            allowed,
            "{detail}: {decision:?}"
        );
    }
}

#[tokio::test]
async fn a_revision_of_another_sessions_live_run_is_refused_before_any_window() {
    // Node `heldElsewhereFailure`: the run's engine is its starting session's; this session cannot stop it.
    let live = json!({"runId": "run-1", "ownedByThisSession": false, "status": "running"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(live),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let Validation::Invalid {
        message,
        error_code,
    } = tool.validate_input(&input, &ctx).await
    else {
        panic!("another session's live run is refused");
    };
    // 9.65 (920): Node's `AMEND_WORKFLOW_ERROR_CODE.HELD_ELSEWHERE`.
    assert_eq!(error_code, Some(30));
    assert!(
        message.starts_with(
            "workflow_run_held_elsewhere: run run-1 is running in another session's process"
        ),
        "{message}"
    );
    assert!(
        message.contains("Amend it from the session that started it"),
        "{message}"
    );
    // A settled run of another session is amended as usual (after its window).
    let settled = json!({"runId": "run-1", "ownedByThisSession": false, "status": "completed"});
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(settled),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port);
    assert!(matches!(
        tool.validate_input(&input, &ctx).await,
        Validation::Ok
    ));
}

/// 9.63 (Node `resolveAmendSubagentModel`): a named model resolves against the catalog, reaches the amend in canonical
/// form, and the result says where the subagents run.
#[tokio::test]
async fn a_subagent_model_resolves_and_reaches_the_amend_and_the_result() {
    let (tool, ctx, _guard, port) = with_catalog(json!({"runId": "run-1", "status": "running"}));
    let input = json!({"run_id": "run-1", "script": REVISED, "subagent_model": "deepseek-v4-pro"});
    let output = validated_run(&tool, input, ctx)
        .await
        .expect("the amend runs");
    let text = output_text(&output);
    assert_eq!(
        port.amends()[0]
            .subagent_model
            .as_ref()
            .and_then(Value::as_str),
        Some("deepseek/deepseek-v4-pro")
    );
    assert!(
        text.contains(" Subagents run on deepseek/deepseek-v4-pro (the main agent stays on the session model)."),
        "{text}"
    );
}

/// 9.63: an omitted model keeps the predecessor's, re-resolved; `null` puts the revision back on the session model.
#[tokio::test]
async fn an_omitted_subagent_model_is_inherited_and_null_clears_it() {
    for (field, expected) in [
        (None, Some("deepseek/deepseek-v4-flash")),
        (Some(Value::Null), None),
    ] {
        let (tool, ctx, _guard, port) = with_catalog(
            json!({"runId": "run-1", "status": "running", "subagentModel": "deepseek/deepseek-v4-flash"}),
        );
        let mut input = json!({"run_id": "run-1", "script": REVISED});
        if let Some(field) = field {
            input["subagent_model"] = field;
        }
        validated_run(&tool, input, ctx)
            .await
            .expect("the amend runs");
        assert_eq!(
            port.amends()[0]
                .subagent_model
                .as_ref()
                .and_then(Value::as_str),
            expected
        );
    }
}

/// 9.63: an inherited model that no longer resolves fails the call before anything stops, and says it was inherited.
#[tokio::test]
async fn an_inherited_subagent_model_that_is_gone_is_refused_as_inherited() {
    let (tool, ctx, _guard, port) = with_catalog(
        json!({"runId": "run-1", "status": "running", "subagentModel": "deepseek/gone"}),
    );
    let input = json!({"run_id": "run-1", "script": REVISED});
    let Validation::Invalid {
        message,
        error_code,
    } = tool.validate_input(&input, &ctx).await
    else {
        panic!("the inherited model is refused");
    };
    // 9.65 (closes 920): Node's `AMEND_WORKFLOW_ERROR_CODE.SUBAGENT_MODEL`.
    assert_eq!(error_code, Some(23));
    assert!(
        message.starts_with("workflow_subagent_model_unresolved: This amend inherited the predecessor run's subagent model (`deepseek/gone`), which is no longer usable. "),
        "{message}"
    );
    assert!(
        message.ends_with("Nothing was stopped or created."),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

/// 9.63 (Node `introduces_providers`): a revision of this session's own run that brings in a provider neither the
/// session nor the predecessor used asks; one that stays on the predecessor's provider does not.
#[tokio::test]
async fn a_revision_that_introduces_a_provider_asks_even_for_the_owner() {
    for (detail, allowed) in [
        (
            json!({"runId": "run-1", "ownedByThisSession": true, "status": "running"}),
            false,
        ),
        (
            json!({"runId": "run-1", "ownedByThisSession": true, "status": "running", "subagentModel": "deepseek/deepseek-v4-flash"}),
            true,
        ),
    ] {
        let (tool, ctx, _guard, _port) = with_catalog(detail.clone());
        let input =
            json!({"run_id": "run-1", "script": REVISED, "subagent_model": "deepseek-v4-pro"});
        let decision = tool.check_permissions(&input, &ctx).await;
        assert_eq!(
            matches!(decision, PermissionDecision::Allow { .. }),
            allowed,
            "{detail}: {decision:?}"
        );
    }
}

/// 9.63: a name the revised script shares with the predecessor keeps the predecessor's binding; the amend carries the
/// table and the result lists it.
#[tokio::test]
async fn the_script_models_keep_the_predecessors_bindings_and_reach_the_amend() {
    let (tool, ctx, _guard, port) = with_catalog(json!({
        "runId": "run-1",
        "status": "running",
        "modelBindings": {"checker": "deepseek/deepseek-v4-flash"}
    }));
    let script = format!("// model: checker\n{REVISED}");
    let output = validated_run(&tool, json!({"run_id": "run-1", "script": script}), ctx)
        .await
        .expect("the amend runs");
    let text = output_text(&output);
    assert_eq!(
        port.amends()[0].model_bindings.clone(),
        Some(json!({"checker": "deepseek/deepseek-v4-flash"}))
    );
    assert!(
        text.contains(" Models named in the script: \"checker\" = deepseek/deepseek-v4-flash."),
        "{text}"
    );
}

/// 9.63: a script model that does not bind is a 9011 diagnostic; nothing is stopped.
#[tokio::test]
async fn an_unbound_script_model_is_reported_and_stops_nothing() {
    let (tool, ctx, _guard, port) = with_catalog(json!({"runId": "run-1", "status": "running"}));
    let script = format!("// model: gpt-9\n{REVISED}");
    let output = validated_run(&tool, json!({"run_id": "run-1", "script": script}), ctx)
        .await
        .expect("the call reports");
    let text = output_text(&output);
    assert!(port.amends().is_empty(), "nothing is stopped");
    assert!(
        text.contains("The model \"gpt-9\" named in the script cannot be used: No configured model matches `gpt-9`."),
        "{text}"
    );
    assert!(text.contains("Run run-1 was not touched."), "{text}");
}

/// 9.63 review: the models the permission decision resolved are the ones the call submits. The catalog is read once,
/// when the window is prepared; a later change does not split the decision from the submission.
#[tokio::test]
async fn the_call_submits_the_models_the_decision_resolved() {
    let port = FakeRun::with_retune(
        RetuneOutcome::Refused(RetuneRefusal::NotLive),
        Some(json!({"runId": "run-1", "status": "running"})),
        Some(CLEAN),
    );
    let (tool, ctx, _guard) = harness(port.clone());
    let models = Arc::new(rust_cli_kernel_api::provider::LateModelDirectory::default());
    assert!(models.set(Arc::new(FirstReadOnly(Default::default()))));
    let tool = tool.with_models(models);
    let input = json!({"run_id": "run-1", "script": REVISED, "subagent_model": "deepseek-v4-pro"});
    run(&tool, input, ctx).await.expect("the amend runs");
    assert_eq!(
        port.amends()[0]
            .subagent_model
            .as_ref()
            .and_then(Value::as_str),
        Some("deepseek/deepseek-v4-pro")
    );
}

/// 9.67 (closes 924): a model failure that reaches the call (the retune race fallback re-resolves the models after the
/// decision) carries Node's `AMEND_WORKFLOW_ERROR_CODE.SUBAGENT_MODEL`, 23, as the validation refusal does.
#[tokio::test]
async fn a_call_time_model_failure_carries_the_subagent_model_code() {
    let owned = json!({
        "runId": "run-1", "ownedByThisSession": true, "status": "running",
        "subagentModel": "deepseek/gone"
    });
    let (tool, ctx, _guard, port) = with_catalog(owned);
    let error = run(&tool, json!({"run_id": "run-1", "max_concurrency": 5}), ctx)
        .await
        .expect_err("the inherited model is gone");
    let ToolError::FailedWithCode { message, code } = error else {
        panic!("a coded failure: {error:?}");
    };
    assert_eq!(code, 23);
    assert!(
        message.starts_with("workflow_subagent_model_unresolved: This amend inherited"),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

/// The window's reply as the tool reads it.
fn adjustments(reply: Value) -> serde_json::Map<String, Value> {
    reply.as_object().cloned().expect("an object")
}

/// A settled run of another session, which opens a window, that ran with a limit of 2 on the flash model.
fn foreign_settled() -> Value {
    json!({
        "runId": "run-1", "ownedByThisSession": false, "status": "completed",
        "maxConcurrency": 2, "subagentModel": "deepseek/deepseek-v4-flash"
    })
}

/// 9.67 (closes 930, Node `workflowAdjustableSettings` through `withWorkflowAdjustableSettings`): the ask carries the
/// settings block next to the revision's resolved settings: the limit inherited from the predecessor and its subagent
/// model in canonical form, which the window's stepper and picker start from.
#[tokio::test]
async fn the_ask_carries_the_adjustable_settings_next_to_the_resolved_settings() {
    let (tool, ctx, _guard, _port) = with_catalog(foreign_settled());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let decision = tool.check_permissions(&input, &ctx).await;
    assert!(
        matches!(decision, PermissionDecision::Ask { .. }),
        "{decision:?}"
    );
    let shown = tool
        .ask_input(&ctx.tool_use)
        .expect("the ask shows an input");
    assert_eq!(shown["run_id"], "run-1");
    assert_eq!(shown["max_concurrency"], 2);
    assert_eq!(shown["subagent_model"], "deepseek/deepseek-v4-flash");
    assert_eq!(
        shown["adjustable_settings"],
        json!({"subagent_model": true, "concurrency_ceiling": 4})
    );
    // The model's own values are replaced by the resolved ones, never kept next to them.
    let own = json!({"run_id": "run-1", "script": REVISED, "max_concurrency": null, "subagent_model": null});
    let ctx = ctx_for(&ctx, "tu-2");
    let _ = tool.check_permissions(&own, &ctx).await;
    let shown = tool
        .ask_input(&ctx.tool_use)
        .expect("the ask shows an input");
    assert!(shown.get("max_concurrency").is_none(), "{shown}");
    assert!(shown.get("subagent_model").is_none(), "{shown}");
}

/// A call context of the same session with another tool use id.
fn ctx_for(ctx: &ToolUseContext, id: &str) -> ToolUseContext {
    let mut next = ctx.clone();
    next.tool_use = rust_cli_kernel_api::ids::ToolUseId::new(id);
    next
}

/// 9.67 (closes 930, Node `applyWorkflowSettingsAdjustments` for AmendWorkflow): the window's changes become the input the
/// call runs. A model resolves to its canonical form and `null` is written as `null`, because an absent key in this tool's
/// input means "keep the predecessor's". The amend gets the changed settings, and the result names them before the usual
/// sentences for what was not changed.
#[tokio::test]
async fn the_adjusted_settings_reach_the_amend_and_the_result_names_them() {
    let (tool, ctx, _guard, port) = with_catalog(foreign_settled());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let _ = tool.check_permissions(&input, &ctx).await;
    let adjusted = tool
        .apply_input_adjustments(
            &ctx.tool_use,
            &input,
            &adjustments(json!({"subagent_model": "deepseek-v4-pro", "max_concurrency": null})),
            &ctx,
        )
        .await
        .expect("the adjustment applies")
        .expect("the input changes");
    assert_eq!(adjusted["subagent_model"], "deepseek/deepseek-v4-pro");
    assert_eq!(adjusted["max_concurrency"], Value::Null);
    let (tx, _rx) = mpsc::channel(4);
    let output = tool.call(adjusted, ctx, tx).await.expect("the amend runs");
    let amend = &port.amends()[0];
    assert_eq!(
        amend.subagent_model.as_ref().and_then(Value::as_str),
        Some("deepseek/deepseek-v4-pro")
    );
    assert_eq!(amend.max_concurrency, Some(4.0), "null is the default");
    let text = output_text(&output);
    assert!(
        text.contains(
            "Before approving, the user adjusted the settings in the confirmation window: subagents run on deepseek/deepseek-v4-pro (the main agent stays on the session model); the limit on subagents at once is back to the default."
        ),
        "{text}"
    );
    assert!(
        !text.contains("Subagents run on"),
        "the usual sentence is not repeated: {text}"
    );
}

/// 9.67 (930): a change equal to what the revision already has is not applied and not told (Node: "a change identical to
/// the original input is not applied"), judged against the settings the decision resolved (the inherited limit and
/// model), not against the model's raw input. `null` for a model the revision did not have is no change either.
#[tokio::test]
async fn an_adjustment_equal_to_the_inherited_settings_is_not_applied() {
    let (tool, ctx, _guard, port) = with_catalog(foreign_settled());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let _ = tool.check_permissions(&input, &ctx).await;
    let adjusted = tool
        .apply_input_adjustments(
            &ctx.tool_use,
            &input,
            &adjustments(
                json!({"subagent_model": "deepseek/deepseek-v4-flash", "max_concurrency": 2}),
            ),
            &ctx,
        )
        .await
        .expect("no failure");
    assert_eq!(adjusted, None, "nothing changed, so the input stays");
    let (tx, _rx) = mpsc::channel(4);
    let output = tool.call(input, ctx, tx).await.expect("the amend runs");
    assert!(!output_text(&output).contains("the user adjusted"));
    assert_eq!(port.amends()[0].max_concurrency, None);
}

/// 9.67 (ocr #625): the result's limit sentence names the limit the revision runs under, the predecessor's when the call
/// omitted it (Node `describeWorkflowRunSettings` over the resolved input), not the default.
#[tokio::test]
async fn the_limit_sentence_names_the_inherited_limit() {
    let (tool, ctx, _guard, _port) = with_catalog(foreign_settled());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let output = run(&tool, input, ctx).await.expect("the amend runs");
    let text = output_text(&output);
    assert!(text.contains("At most 2 subagents run at once"), "{text}");
}

/// 9.67 (ocr #625): an adjustment that would leave only `max_concurrency` changes the route (the call would retune before
/// it takes its approval), so it is refused with the subagent model code.
#[tokio::test]
async fn an_adjustment_that_leaves_only_the_limit_is_refused() {
    let (tool, ctx, _guard, port) = with_catalog(foreign_settled());
    let input = json!({"run_id": "run-1"});
    let _ = tool.check_permissions(&input, &ctx).await;
    let error = tool
        .apply_input_adjustments(
            &ctx.tool_use,
            &input,
            &adjustments(json!({"max_concurrency": 3})),
            &ctx,
        )
        .await
        .expect_err("the route would change");
    let ToolError::FailedWithCode { code, .. } = error else {
        panic!("a coded failure: {error:?}");
    };
    assert_eq!(code, 23);
    assert!(port.amends().is_empty());
}

/// 9.67 (930): a model chosen in the window that cannot be resolved now refuses the call with Node's text and
/// `AMEND_WORKFLOW_ERROR_CODE.SUBAGENT_MODEL` (23), and nothing starts.
#[tokio::test]
async fn an_adjusted_model_that_does_not_resolve_fails_with_the_subagent_model_code() {
    let (tool, ctx, _guard, port) = with_catalog(foreign_settled());
    let input = json!({"run_id": "run-1", "script": REVISED});
    let _ = tool.check_permissions(&input, &ctx).await;
    let error = tool
        .apply_input_adjustments(
            &ctx.tool_use,
            &input,
            &adjustments(json!({"subagent_model": "gpt-9"})),
            &ctx,
        )
        .await
        .expect_err("a model that does not resolve fails");
    let ToolError::FailedWithCode { message, code } = error else {
        panic!("a coded failure: {error:?}");
    };
    assert_eq!(code, 23);
    assert!(
        message.starts_with("workflow_subagent_model_unresolved: the subagent model the user chose in the confirmation window cannot be used now. No configured model matches `gpt-9`."),
        "{message}"
    );
    assert!(
        message.ends_with(" Nothing was started; ask the user which model to use."),
        "{message}"
    );
    assert!(port.amends().is_empty());
}

/// 9.66 (divergence 141, Node `withWorkflowRefineDeniedFollowUp` covers AmendWorkflow too): Refine in this tool's window
/// refuses the call and the feedback follows as a user message.
#[tokio::test]
async fn refine_refuses_an_amend_and_the_feedback_follows_as_a_user_message() {
    let (tool, ctx, _guard) = harness(FakeRun::new(
        Answer::Started { superseded: None },
        Some(CLEAN),
    ));
    let refused = tool
        .refined(&ctx.tool_use, "keep the first phase")
        .expect("the tool takes Refine");
    assert!(refused.output.is_error);
    assert_eq!(
        output_text(&refused.output),
        "The workflow run was not approved by the user."
    );
    let [Message::Attachment(steer)] = refused.new_messages.as_slice() else {
        panic!("one follow-up message: {:?}", refused.new_messages);
    };
    assert_eq!(
        rust_cli_kernel_api::hooks::queued_command::sourced(steer),
        Some(("workflow_refine_feedback", "keep the first phase"))
    );
    // 9.67 (closes 932): Node's message id, which the store dates by.
    assert_eq!(steer.id.created_ms(), Some(1_700_000_000_123));
}
