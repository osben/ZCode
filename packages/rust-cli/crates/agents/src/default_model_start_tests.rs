//! Fork (upstream 4.1.2, specs/fork-rust-subagent-default-flash.md): the default Flash rule at a real child start.

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::provider::{CatalogModel, ModelCatalog, ModelDirectory, WireProtocol};
use rust_cli_kernel_api::subagent_config::{
    ProfileSource, SubagentConfigSource, SubagentProfile, SubagentSnapshot,
};
use serde_json::json;

use crate::test_support::{Harness, desktop_harness, harness, text};

const PLAN: &str = "account:zai-individual-coding-plan";

struct PlanModels(Vec<(&'static str, &'static str)>);

#[async_trait]
impl ModelDirectory for PlanModels {
    async fn catalog(&self) -> ModelCatalog {
        ModelCatalog {
            revision: 1,
            models: self
                .0
                .iter()
                .map(|(provider, model)| CatalogModel {
                    provider: (*provider).to_owned(),
                    provider_name: (*provider).to_owned(),
                    model: (*model).to_owned(),
                    protocol: WireProtocol::OpenAiChatCompletions,
                    reasoning_levels: vec!["low".to_owned(), "high".to_owned()],
                    default_reasoning_level: Some("high".to_owned()),
                    context_window: 200_000,
                    max_output_tokens: 32_000,
                    capabilities: Default::default(),
                    connection: None,
                    host: None,
                })
                .collect(),
            default: None,
        }
    }
}

struct FixedHost(SubagentSnapshot);

#[async_trait]
impl SubagentConfigSource for FixedHost {
    async fn read(&self, _session: &SessionId) -> Result<Option<SubagentSnapshot>, String> {
        Ok(Some(self.0.clone()))
    }
}

fn with_catalog(
    harness: &Harness,
    parent: (&str, &str),
    models: Vec<(&'static str, &'static str)>,
) {
    harness.catalog.set_models(Arc::new(PlanModels(models)));
    *harness.parent_selection.lock().unwrap() = ModelSelection {
        reasoning: Some("max".to_owned()),
        ..ModelSelection::new(parent.0, parent.1)
    };
}

fn coding_plan_models() -> Vec<(&'static str, &'static str)> {
    vec![
        (PLAN, "GLM-5.4"),
        (PLAN, "GLM-5.3"),
        (PLAN, "GLM-5.3-Flash"),
    ]
}

fn snapshot(
    profiles: Vec<SubagentProfile>,
    explore: Option<ModelSelection>,
    inherit_parent: &[&str],
) -> SubagentSnapshot {
    SubagentSnapshot::Ready {
        profiles,
        explore,
        general_purpose: None,
        inherit_parent: inherit_parent
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        plugins: Default::default(),
    }
}

/// Runs the built-in `agent_type` in the foreground and returns the selection its child ran with.
async fn child_selection(harness: &Harness, agent_type: &str) -> ModelSelection {
    let done = harness
        .call(
            "sess_parent",
            "Agent",
            json!({"description": "Find", "prompt": "List.", "subagent_type": agent_type, "run_in_background": false}),
        )
        .await;
    assert!(!done.is_error, "{}", text(&done));
    harness
        .seen()
        .last()
        .expect("a child run")
        .request
        .selection
        .clone()
}

/// A coding-plan parent on GLM-5.4 gives Flash to Explore and to general-purpose; the reasoning level is Flash's own
/// default, not the parent's.
#[tokio::test]
async fn a_coding_plan_parent_on_glm_5_4_runs_the_built_ins_on_flash() {
    let harness = harness(None);
    with_catalog(&harness, (PLAN, "GLM-5.4"), coding_plan_models());
    for agent_type in ["Explore", "general-purpose"] {
        let selection = child_selection(&harness, agent_type).await;
        assert_eq!(selection.provider, PLAN, "{agent_type}");
        assert_eq!(selection.model, "GLM-5.3-Flash", "{agent_type}");
        assert_eq!(selection.reasoning.as_deref(), Some("high"), "{agent_type}");
    }
}

/// A provider that is not a coding-plan account, and a catalog without the Flash model, keep the parent's model.
#[tokio::test]
async fn other_parents_and_a_catalog_without_flash_follow_the_parent() {
    let harness = harness(None);
    with_catalog(
        &harness,
        ("custom-openai", "GLM-5.4"),
        vec![
            ("custom-openai", "GLM-5.4"),
            ("custom-openai", "GLM-5.3-Flash"),
        ],
    );
    for agent_type in ["Explore", "general-purpose"] {
        let selection = child_selection(&harness, agent_type).await;
        assert_eq!(selection.provider, "custom-openai", "{agent_type}");
        assert_eq!(selection.model, "GLM-5.4", "{agent_type}");
        assert_eq!(selection.reasoning.as_deref(), Some("max"), "{agent_type}");
    }
    with_catalog(&harness, (PLAN, "GLM-5.4"), vec![(PLAN, "GLM-5.4")]);
    let selection = child_selection(&harness, "Explore").await;
    assert_eq!(selection.model, "GLM-5.4");
}

/// Without a model catalog the rule cannot resolve Flash: the child follows the parent.
#[tokio::test]
async fn without_a_model_catalog_the_child_follows_the_parent() {
    let harness = harness(None);
    *harness.parent_selection.lock().unwrap() = ModelSelection::new(PLAN, "GLM-5.4");
    let selection = child_selection(&harness, "Explore").await;
    assert_eq!(selection.model, "GLM-5.4");
}

/// The Host's inherit list keeps the listed built-in on the parent's model; the other built-in still gets Flash.
#[tokio::test]
async fn the_inherit_list_keeps_the_listed_built_in_on_the_parent_model() {
    let harness = desktop_harness();
    with_catalog(&harness, (PLAN, "GLM-5.4"), coding_plan_models());
    harness.catalog.set_host(Arc::new(FixedHost(snapshot(
        Vec::new(),
        None,
        &["Explore"],
    ))));
    let explore = child_selection(&harness, "Explore").await;
    assert_eq!(explore.model, "GLM-5.4");
    assert_eq!(explore.reasoning.as_deref(), Some("max"));
    let general = child_selection(&harness, "general-purpose").await;
    assert_eq!(general.model, "GLM-5.3-Flash");
}

/// A Settings override of the built-in wins over the rule, also when the agent is on the inherit list.
#[tokio::test]
async fn a_settings_override_wins_over_the_rule() {
    let harness = desktop_harness();
    with_catalog(&harness, (PLAN, "GLM-5.4"), coding_plan_models());
    let mut override_selection = ModelSelection::new(PLAN, "GLM-5.3");
    override_selection.reasoning = Some("low".to_owned());
    harness.catalog.set_host(Arc::new(FixedHost(snapshot(
        Vec::new(),
        Some(override_selection),
        &["Explore"],
    ))));
    let explore = child_selection(&harness, "Explore").await;
    assert_eq!(explore.model, "GLM-5.3");
    assert_eq!(explore.reasoning.as_deref(), Some("low"));
}

/// A user or project profile named like a built-in is no built-in: it keeps the parent's model (it has no selection of
/// its own) and the rule does not touch it.
#[tokio::test]
async fn a_profile_named_like_a_built_in_is_untouched() {
    let harness = desktop_harness();
    with_catalog(&harness, (PLAN, "GLM-5.4"), coding_plan_models());
    let profile = SubagentProfile {
        name: "Explore".to_owned(),
        description: "Mine.".to_owned(),
        source: ProfileSource::User,
        system_prompt: "Mine.".to_owned(),
        selection: None,
        tools: None,
        disallowed_tools: Vec::new(),
        max_turns: None,
        background: false,
        permission_mode: None,
        inject_agents_md: true,
        mcp_servers: None,
        skills: None,
        memory: None,
    };
    harness
        .catalog
        .set_host(Arc::new(FixedHost(snapshot(vec![profile], None, &[]))));
    let selection = child_selection(&harness, "Explore").await;
    assert_eq!(selection.model, "GLM-5.4");
}
