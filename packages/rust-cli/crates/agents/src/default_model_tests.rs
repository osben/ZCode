use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::provider::{CatalogModel, ModelCatalog, WireProtocol};

use super::{applies_to, flash_selection};
use crate::definitions::{AgentSource, builtins};

const ZAI_INDIVIDUAL: &str = "account:zai-individual-coding-plan";
const ZAI_TEAM: &str = "account:zai-team-coding-plan";
const BIGMODEL_INDIVIDUAL: &str = "account:bigmodel-individual-coding-plan";
const BIGMODEL_TEAM: &str = "account:bigmodel-team-coding-plan";

fn model(provider: &str, id: &str, levels: &[&str], default: Option<&str>) -> CatalogModel {
    CatalogModel {
        provider: provider.to_owned(),
        provider_name: provider.to_owned(),
        model: id.to_owned(),
        protocol: WireProtocol::OpenAiChatCompletions,
        reasoning_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
        default_reasoning_level: default.map(str::to_owned),
        context_window: 200_000,
        max_output_tokens: 32_000,
        capabilities: Default::default(),
        connection: None,
        host: None,
    }
}

/// Every coding-plan provider serves GLM-5.4, GLM-5.3 and GLM-5.3-Flash (default level `high`).
fn catalog() -> ModelCatalog {
    let mut models = Vec::new();
    for provider in [ZAI_INDIVIDUAL, ZAI_TEAM, BIGMODEL_INDIVIDUAL, BIGMODEL_TEAM] {
        models.push(model(provider, "GLM-5.4", &["high", "max"], None));
        models.push(model(provider, "GLM-5.3", &["high", "max"], None));
        models.push(model(
            provider,
            "GLM-5.3-Flash",
            &["low", "medium", "high"],
            Some("high"),
        ));
    }
    models.push(model("custom-openai", "GLM-5.3-Flash", &["low"], None));
    ModelCatalog {
        revision: 1,
        models,
        default: None,
    }
}

fn parent(provider: &str, id: &str) -> ModelSelection {
    ModelSelection::new(provider, id)
}

fn built_in(name: &str) -> crate::definitions::AgentDefinition {
    builtins()
        .into_iter()
        .find(|definition| definition.agent_type == name)
        .expect("built-in")
}

/// A coding-plan parent on GLM-5.4 or GLM-5.3 gets Flash on the same provider, for each of the four providers.
#[test]
fn a_coding_plan_parent_on_glm_5_4_or_5_3_gets_flash() {
    let catalog = catalog();
    for provider in [ZAI_INDIVIDUAL, ZAI_TEAM, BIGMODEL_INDIVIDUAL, BIGMODEL_TEAM] {
        for id in ["GLM-5.4", "GLM-5.3", "glm-5.4", "Glm-5.3"] {
            let flash = flash_selection(&catalog, &parent(provider, id))
                .unwrap_or_else(|| panic!("{provider}/{id}"));
            assert_eq!(flash.provider, provider);
            assert_eq!(flash.model, "GLM-5.3-Flash");
            assert_eq!(flash.reasoning.as_deref(), Some("high"));
        }
    }
}

/// The Flash level is the catalog's default, else its last level (Node `completeMissingReasoningLevel`).
#[test]
fn the_flash_level_is_the_catalogs_default_else_its_last() {
    let mut catalog = catalog();
    for entry in &mut catalog.models {
        if entry.model == "GLM-5.3-Flash" {
            entry.default_reasoning_level = None;
        }
    }
    let flash = flash_selection(&catalog, &parent(ZAI_INDIVIDUAL, "GLM-5.4")).expect("flash");
    assert_eq!(flash.reasoning.as_deref(), Some("high"));
    for entry in &mut catalog.models {
        if entry.model == "GLM-5.3-Flash" {
            entry.reasoning_levels = vec!["medium".to_owned(), "low".to_owned()];
        }
    }
    let flash = flash_selection(&catalog, &parent(ZAI_INDIVIDUAL, "GLM-5.4")).expect("flash");
    assert_eq!(flash.reasoning.as_deref(), Some("low"));
}

/// A provider outside the four coding-plan accounts, or another model of a coding-plan account, follows the parent.
#[test]
fn other_providers_and_models_follow_the_parent() {
    let catalog = catalog();
    for selection in [
        parent("custom-openai", "GLM-5.4"),
        parent("account:zai-start-plan", "GLM-5.3"),
        parent("zai-api", "GLM-5.3"),
        parent(ZAI_INDIVIDUAL, "GLM-5.2"),
        parent(ZAI_TEAM, "GLM-5.3-Flash"),
        parent(BIGMODEL_TEAM, "claude-opus-5"),
    ] {
        assert_eq!(flash_selection(&catalog, &selection), None, "{selection:?}");
    }
}

/// A catalog that does not serve the Flash model for the parent's provider leaves the child on the parent's model.
#[test]
fn a_catalog_without_the_flash_model_follows_the_parent() {
    let mut catalog = catalog();
    catalog
        .models
        .retain(|entry| !(entry.provider == ZAI_INDIVIDUAL && entry.model == "GLM-5.3-Flash"));
    assert_eq!(
        flash_selection(&catalog, &parent(ZAI_INDIVIDUAL, "GLM-5.4")),
        None
    );
    assert!(flash_selection(&catalog, &parent(ZAI_TEAM, "GLM-5.4")).is_some());
    assert_eq!(
        flash_selection(&ModelCatalog::default(), &parent(ZAI_TEAM, "GLM-5.4")),
        None
    );
}

/// Only the built-in Explore and general-purpose without a selection and not on the inherit list; not Plan, not a
/// plugin, user or project agent, not an agent with its own selection.
#[test]
fn the_rule_covers_only_the_plain_built_ins() {
    assert!(applies_to(&built_in("Explore")));
    assert!(applies_to(&built_in("general-purpose")));
    assert!(!applies_to(&built_in("Plan")));

    let mut inherited = built_in("Explore");
    inherited.inherit_parent_model = true;
    assert!(!applies_to(&inherited));

    let mut overridden = built_in("general-purpose");
    overridden.selection = Some(parent("custom-openai", "gpt-x"));
    assert!(!applies_to(&overridden));

    for source in [AgentSource::Plugin, AgentSource::User, AgentSource::Project] {
        let mut profile = built_in("Explore");
        profile.source = source;
        assert!(!applies_to(&profile), "{source:?}");
    }
    let mut named = built_in("general-purpose");
    named.agent_type = "reviewer".to_owned();
    assert!(!applies_to(&named));
}
