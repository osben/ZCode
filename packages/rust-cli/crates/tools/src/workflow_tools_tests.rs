use serde_json::json;

use super::*;
use rust_cli_kernel_api::tool_names;

#[test]
fn the_contracts_are_node_s_ten_workflow_tools_and_list_models_in_node_s_order() {
    let contracts = contracts();
    let names: Vec<&str> = contracts
        .iter()
        .map(|contract| contract.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            tool_names::CREATE_WORKFLOW,
            tool_names::AMEND_WORKFLOW,
            tool_names::SAVE_WORKFLOW,
            tool_names::EVAL_WORKFLOW_SNIPPET,
            tool_names::LIST_WORKFLOW_RUNS,
            tool_names::GET_WORKFLOW_RUN,
            tool_names::RESUME_WORKFLOW_RUN,
            tool_names::RESOLVE_WORKFLOW_QUESTION,
            tool_names::FILL_WORKFLOW_HOLE,
            tool_names::LIST_SAVED_WORKFLOWS,
            tool_names::LIST_MODELS,
        ]
    );
    // The set is the canonical array in tool_names, so a new member is caught here.
    for name in tool_names::DYNAMIC_WORKFLOW_TOOLS {
        assert!(names.contains(&name), "{name} has no contract");
    }
}

/// Upstream 4.1.2 wording (specs/fork-rust-412-pdf-ref-wording.md): the run tools no longer send the model to
/// TaskOutput. A run this session started is waited for by ending the turn.
#[test]
fn the_run_tools_tell_the_model_to_end_its_turn_not_to_poll() {
    let description = |name: &str| {
        contracts()
            .iter()
            .find(|contract| contract.name == name)
            .unwrap_or_else(|| panic!("{name} has no contract"))
            .description
            .to_owned()
    };
    let get = description(tool_names::GET_WORKFLOW_RUN);
    assert!(get.contains(
        "- This is an instant snapshot and never waits. To wait for a run THIS session started, end your turn: its completion notification wakes you. GetWorkflowRun is the right tool when you need the state now, or when the run belongs to another session (its notification never comes here)."
    ));
    assert!(!get.contains("TaskOutput"));
    let resume = description(tool_names::RESUME_WORKFLOW_RUN);
    assert!(resume.contains(
        "- The resumed run is backgrounded: you will be notified with the final output when it completes. Do not poll it; continue with other work, or end your turn if the user asked you to wait."
    ));
    assert!(!resume.contains("TaskOutput"));
}

#[test]
fn every_contract_carries_a_provider_description_and_an_object_schema() {
    for contract in contracts() {
        assert!(
            !contract.description.is_empty(),
            "{} has no description",
            contract.name
        );
        assert_eq!(
            contract.input_schema["type"], "object",
            "{} input schema is not an object",
            contract.name
        );
    }
}

#[test]
fn without_an_analyzer_only_the_two_catalog_reads_are_registered() {
    let names: Vec<String> = workflow_tools(
        None,
        std::path::PathBuf::from("/home"),
        None,
        None,
        Arc::default(),
        crate::test_more::NodeShapedIds::shared(),
    )
    .iter()
    .map(|tool| tool.name().to_owned())
    .collect();
    assert_eq!(names, ["ListSavedWorkflows", "ListModels"]);
}

#[test]
fn with_an_analyzer_create_amend_and_save_workflow_are_registered_before_list_saved_workflows() {
    let analyzer: std::sync::Arc<dyn rust_cli_kernel_api::workflow_analysis::WorkflowAnalyzer> =
        std::sync::Arc::new(NoAnalyzer);
    let tools = workflow_tools(
        Some(analyzer),
        std::path::PathBuf::from("/home"),
        None,
        None,
        Arc::default(),
        crate::test_more::NodeShapedIds::shared(),
    );
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        names,
        [
            "CreateWorkflow",
            "AmendWorkflow",
            "FillWorkflowHole",
            "SaveWorkflow",
            "ListSavedWorkflows",
            "ListModels"
        ]
    );
    for tool in &tools {
        assert!(tool.should_defer(), "{} is deferred", tool.name());
        let contract = contract(tool.name());
        assert_eq!(tool.description(&prompt()), contract.description);
        assert_eq!(tool.input_schema(), contract.input_schema);
    }
}

// W7-8c: EvalWorkflowSnippet is registered only with a snippet port, between SaveWorkflow and ListSavedWorkflows (Node's
// order in `handlers/index.ts`).
#[test]
fn with_a_snippet_port_eval_workflow_snippet_is_registered_after_save_and_before_list_saved() {
    let analyzer: std::sync::Arc<dyn rust_cli_kernel_api::workflow_analysis::WorkflowAnalyzer> =
        std::sync::Arc::new(NoAnalyzer);
    let snippets: std::sync::Arc<dyn rust_cli_kernel_api::workflow_snippet::WorkflowSnippetPort> =
        std::sync::Arc::new(NoSnippets);
    let tools = workflow_tools(
        Some(analyzer),
        std::path::PathBuf::from("/home"),
        None,
        Some(snippets.clone()),
        Arc::default(),
        crate::test_more::NodeShapedIds::shared(),
    );
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        names,
        [
            "CreateWorkflow",
            "AmendWorkflow",
            "FillWorkflowHole",
            "SaveWorkflow",
            "EvalWorkflowSnippet",
            "ListSavedWorkflows",
            "ListModels"
        ]
    );
    for tool in &tools {
        assert!(tool.should_defer(), "{} is deferred", tool.name());
        let contract = contract(tool.name());
        assert_eq!(tool.description(&prompt()), contract.description);
        assert_eq!(tool.input_schema(), contract.input_schema);
    }
    let alone = workflow_tools(
        None,
        std::path::PathBuf::from("/home"),
        None,
        Some(snippets),
        Arc::default(),
        crate::test_more::NodeShapedIds::shared(),
    );
    let names: Vec<&str> = alone.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        names,
        ["EvalWorkflowSnippet", "ListSavedWorkflows", "ListModels"]
    );
}

struct NoSnippets;

#[async_trait::async_trait]
impl rust_cli_kernel_api::workflow_snippet::WorkflowSnippetPort for NoSnippets {
    async fn check(
        &self,
        _code: &str,
    ) -> Result<
        rust_cli_kernel_api::workflow_snippet::SnippetCheck,
        rust_cli_kernel_api::workflow_snippet::WorkflowSnippetError,
    > {
        unreachable!("registration does not check")
    }

    async fn eval(
        &self,
        _request: rust_cli_kernel_api::workflow_snippet::SnippetRequest,
    ) -> Result<
        rust_cli_kernel_api::workflow_snippet::SnippetOutcome,
        rust_cli_kernel_api::workflow_snippet::WorkflowSnippetError,
    > {
        unreachable!("registration does not run")
    }
}

fn prompt() -> rust_cli_kernel_api::tool::PromptContext {
    rust_cli_kernel_api::tool::PromptContext {
        tool_names: Vec::new(),
        mode: rust_cli_kernel_api::permission::PermissionMode::Default,
    }
}

struct NoAnalyzer;

#[async_trait::async_trait]
impl rust_cli_kernel_api::workflow_analysis::WorkflowAnalyzer for NoAnalyzer {
    async fn analyze(
        &self,
        _script: &str,
    ) -> Result<
        rust_cli_kernel_api::workflow_analysis::WorkflowAnalysis,
        rust_cli_kernel_api::workflow_analysis::WorkflowAnalysisError,
    > {
        unreachable!("registration does not analyze")
    }
}

#[test]
fn an_amendment_skips_confirmation_only_for_an_owned_predecessor_not_stopped_by_the_user() {
    assert!(is_amend_workflow_owned_predecessor(&json!({
        "owned_by_this_session": true,
        "stop_reason": "model",
    })));
    assert!(is_amend_workflow_owned_predecessor(&json!({
        "owned_by_this_session": true,
    })));
    // A user stop is the user's own decision: ask again.
    assert!(!is_amend_workflow_owned_predecessor(&json!({
        "owned_by_this_session": true,
        "stop_reason": "user",
    })));
    // A new provider in the revision is not confirmation-free, even for an owned run.
    assert!(!is_amend_workflow_owned_predecessor(&json!({
        "owned_by_this_session": true,
        "introduces_providers": ["openai/gpt"],
    })));
    assert!(!is_amend_workflow_owned_predecessor(&json!({
        "owned_by_this_session": false,
    })));
    assert!(!is_amend_workflow_owned_predecessor(&json!("owned")));
    assert!(!is_amend_workflow_owned_predecessor(&json!(null)));
}

#[test]
fn a_hole_fill_skips_confirmation_only_for_a_hole_of_this_session() {
    assert!(is_fill_workflow_hole_owned_run(
        &json!({ "owned_by_this_session": true })
    ));
    assert!(!is_fill_workflow_hole_owned_run(
        &json!({ "owned_by_this_session": false })
    ));
    assert!(!is_fill_workflow_hole_owned_run(
        &json!({ "owned_by_this_session": "true" })
    ));
    assert!(!is_fill_workflow_hole_owned_run(&json!(true)));
}
