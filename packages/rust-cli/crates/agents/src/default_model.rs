//! Fork (upstream 4.1.2): the default model of a built-in subagent
//! (specs/fork-rust-subagent-default-flash.md; the upstream CLI's `resolveSubagentDefaultFlashSelection`).
//!
//! A built-in `Explore` or `general-purpose` child of a Coding Plan parent on GLM-5.4 or GLM-5.3 runs on the same
//! provider's GLM-5.3-Flash, unless it has its own selection (a Settings override) or the Host listed it in
//! `builtInModelInheritParent`.

use rust_cli_base::account::CODING_PLAN_PROVIDERS;
use rust_cli_base::models::{GLM_5_3_ACCOUNT, GLM_5_3_FLASH_ACCOUNT, GLM_5_4_ACCOUNT};
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::provider::ModelCatalog;

use crate::context::AgentCatalog;
use crate::definitions::{AgentDefinition, AgentSource, EXPLORE, GENERAL_PURPOSE};

/// Whether the rule may apply to `definition` (Node: `profile.source === "built-in"`, no profile selection, and
/// `inheritParentModel !== true`). The `model` field is no input: a built-in's own `inherit` is Rust's marker.
pub(crate) fn applies_to(definition: &AgentDefinition) -> bool {
    definition.source == AgentSource::BuiltIn
        && (definition.agent_type == EXPLORE || definition.agent_type == GENERAL_PURPOSE)
        && definition.selection.is_none()
        && !definition.inherit_parent_model
}

/// The Flash selection for a child of `parent`, when the parent is a Coding Plan account on GLM-5.4 or GLM-5.3 and
/// `catalog` serves the Flash model. The level is the catalog's default for it (Node `completeMissingReasoningLevel`).
pub(crate) fn flash_selection(
    catalog: &ModelCatalog,
    parent: &ModelSelection,
) -> Option<ModelSelection> {
    if !CODING_PLAN_PROVIDERS.contains(&parent.provider.as_str()) {
        return None;
    }
    // Node compares after `normalizeOfficialGlmModelId`, a case-insensitive lookup of the official ids.
    if ![GLM_5_4_ACCOUNT, GLM_5_3_ACCOUNT]
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&parent.model))
    {
        return None;
    }
    let flash = catalog
        .models
        .iter()
        .find(|entry| entry.provider == parent.provider && entry.model == GLM_5_3_FLASH_ACCOUNT)?;
    Some(ModelSelection {
        provider: parent.provider.clone(),
        model: flash.model.clone(),
        reasoning: flash.default_level(),
        connection: parent.connection.clone(),
    })
}

impl AgentCatalog {
    /// The default selection of a child of `definition` under the parent selection `parent`; None leaves the child
    /// on the parent's model (or its own selection). Without a model catalog the rule cannot resolve the Flash model.
    pub(crate) async fn default_selection(
        &self,
        definition: &AgentDefinition,
        parent: &ModelSelection,
    ) -> Option<ModelSelection> {
        if !applies_to(definition) {
            return None;
        }
        let catalog = self.model_catalog().await?;
        flash_selection(&catalog, parent)
    }
}

#[cfg(test)]
#[path = "default_model_tests.rs"]
mod tests;
