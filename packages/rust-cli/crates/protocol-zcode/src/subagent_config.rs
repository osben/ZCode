//! Fork (desktop App): the Host's runtime preferences and the subagent snapshot
//! (specs/fork-rust-subagent-runtime-config.md, specs/fork-rust-tool-search-mode.md). One reverse request,
//! `session/requestRuntimePreferences`, is asked once per root session; its answer feeds both the subagent gate
//! (`subagentRuntimeConfigEnabled`), the tool-search mode (`toolSearchMode`) and the project memory switch
//! (`memoryEnabled`, `memoryIndexAsContext`), as Node's one startup snapshot does. The
//! snapshot itself is `subagents/readRuntimeConfig`. Both are reverse requests like the credential cipher's.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::project_memory::{HostMemory, ProjectMemorySource};
use rust_cli_kernel_api::subagent_config::{
    ProfileSource, SubagentConfigSource, SubagentProfile, SubagentSnapshot,
};
use rust_cli_kernel_api::tool_search_mode::ToolSearchModeSource;
use rust_cli_prompts::models::HostToolSearchMode;
use serde_json::{Value, json};

use crate::context::Context;
use crate::inbound::Inbound;

pub const PREFERENCES: &str = "session/requestRuntimePreferences";
pub const READ: &str = "subagents/readRuntimeConfig";
/// Node `ZCODE_SESSION_RUNTIME_PREFERENCES_REQUEST_TIMEOUT_MS`, for both requests.
const LIMIT: Duration = Duration::from_secs(15);
/// JSON-RPC method not found, and the App's unsupported-capability code: a Host without the feature (Node's
/// compatibility fallback).
const NOT_OFFERED: [i64; 2] = [-32601, -32020];

/// One reverse request to the Host, bounded by `limit` in all: the wait for the attach acknowledgement and the answer
/// together. `Ok(Err((code, message)))` is the Host's JSON-RPC error. A Host that promised the attach acknowledgement drops
/// reverse requests sent before it, so the wait for it is part of the same bound (as the credential cipher's); `ready`
/// records inside the bound that the wait ended, so the timeout names the right step. The one channel of every Host
/// preference read (this file and `reply_language.rs`).
pub(crate) async fn ask_host(
    context: &Context,
    limit: Duration,
    method: &str,
    params: &Value,
) -> Result<Result<Value, (i64, String)>, String> {
    let ready = AtomicBool::new(false);
    let answer = tokio::time::timeout(limit, async {
        context.host_ready().await;
        ready.store(true, Ordering::SeqCst);
        context.peer.request(method, params).await
    })
    .await;
    match answer {
        Err(_) if !ready.load(Ordering::SeqCst) => Err(format!(
            "the host did not acknowledge the attach in time before {method}"
        )),
        Err(_) => Err(format!("{method} did not reply in time")),
        Ok(Err(error)) => Ok(Err((error.code, error.message))),
        Ok(Ok(result)) => Ok(Ok(result)),
    }
}

/// What a root session's preferences answer holds. A Host without the feature answers the defaults (Node's fallback:
/// subagent config off, tool search off, memory off).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Answer {
    subagent_config: bool,
    tool_search: HostToolSearchMode,
    memory: HostMemory,
}

/// The one reader of `session/requestRuntimePreferences`: asks once per root session and remembers the answer (never a
/// failure), so the subagent gate and the tool-search mode share one request.
pub struct HostPreferences {
    context: Arc<Context>,
    limit: Duration,
    answers: Mutex<HashMap<SessionId, Arc<tokio::sync::OnceCell<Answer>>>>,
}

impl HostPreferences {
    pub fn new(context: Arc<Context>) -> Arc<Self> {
        Self::with_limit(context, LIMIT)
    }

    pub(crate) fn with_limit(context: Arc<Context>, limit: Duration) -> Arc<Self> {
        Arc::new(Self {
            context,
            limit,
            answers: Mutex::default(),
        })
    }

    /// `Ok(Err((code, message)))` is the Host's JSON-RPC error. A Host that promised the attach acknowledgement drops
    /// reverse requests sent before it, so the wait for it is part of the same bound (as the credential cipher's);
    /// `ready` records inside the bound that the wait ended, so the timeout names the right step.
    async fn ask(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Result<Value, (i64, String)>, String> {
        ask_host(&self.context, self.limit, method, params).await
    }

    /// The session's answer. One request is in flight per session generation, shared by every reader (the subagent gate,
    /// the tool-search mode and the memory switch), as Node derives all startup fields from one response. A failed
    /// request leaves the cell empty, so the next call asks again. A close removes the cell: a request still pending then
    /// fills an orphaned one, and a reopen asks afresh.
    async fn answer(&self, session: &SessionId, workspace: &Value) -> Result<Answer, String> {
        let cell = self
            .answers
            .lock_unpoisoned()
            .entry(session.clone())
            .or_default()
            .clone();
        cell.get_or_try_init(|| self.request(session, workspace))
            .await
            .copied()
    }

    async fn request(&self, session: &SessionId, workspace: &Value) -> Result<Answer, String> {
        let params = json!({
            "sessionId": session.as_str(),
            "scope": "runtime-materialization",
            "workspace": workspace,
        });
        match self.ask(PREFERENCES, &params).await? {
            Err((code, _)) if NOT_OFFERED.contains(&code) => Ok(Answer::default()),
            Err((code, message)) => Err(format!(
                "{PREFERENCES} failed (JSON-RPC error {code}: {message})"
            )),
            Ok(result) => {
                Inbound::get()
                    .reply(PREFERENCES, &result)
                    .map_err(|error| format!("invalid {PREFERENCES} reply: {error}"))?;
                Ok(Answer {
                    subagent_config: result["subagentRuntimeConfigEnabled"] == true,
                    // An absent field is off (shared compat default); the inbound check already refused other values.
                    tool_search: result["toolSearchMode"]
                        .as_str()
                        .and_then(HostToolSearchMode::parse)
                        .unwrap_or_default(),
                    // Absent is off; the inbound check already refused a non-boolean (zod `z.boolean().default(false)`).
                    memory: HostMemory {
                        enabled: result["memoryEnabled"] == true,
                        index_as_context: result["memoryIndexAsContext"] == true,
                    },
                })
            }
        }
    }

    fn forget(&self, session: &SessionId) {
        self.answers.lock_unpoisoned().remove(session);
    }
}

/// Reads the snapshot through the Host (desktop app-server).
pub struct HostSubagentConfig {
    preferences: Arc<HostPreferences>,
}

impl HostSubagentConfig {
    pub fn new(preferences: Arc<HostPreferences>) -> Self {
        Self { preferences }
    }

    #[cfg(test)]
    pub(crate) fn with_limit(context: Arc<Context>, limit: Duration) -> Self {
        Self::new(HostPreferences::with_limit(context, limit))
    }

    #[cfg(test)]
    pub(crate) fn preferences(&self) -> Arc<HostPreferences> {
        self.preferences.clone()
    }

    async fn offered(&self, session: &SessionId, workspace: &Value) -> Result<bool, String> {
        Ok(self
            .preferences
            .answer(session, workspace)
            .await?
            .subagent_config)
    }
}

/// The tool-search mode of a root session from the same preferences answer.
pub struct HostToolSearchSource {
    preferences: Arc<HostPreferences>,
}

impl HostToolSearchSource {
    pub fn new(preferences: Arc<HostPreferences>) -> Self {
        Self { preferences }
    }
}

#[async_trait]
impl ToolSearchModeSource for HostToolSearchSource {
    async fn read(&self, session: &SessionId) -> Result<HostToolSearchMode, String> {
        let workspace = self
            .preferences
            .context
            .workspace_ref(session.as_str())
            .ok_or_else(|| "the session is not open in this agent".to_owned())?;
        Ok(self
            .preferences
            .answer(session, &workspace)
            .await?
            .tool_search)
    }

    fn forget(&self, session: &SessionId) {
        self.preferences.forget(session);
    }
}

/// The project memory switch of a root session from the same preferences answer.
pub struct HostProjectMemorySource {
    preferences: Arc<HostPreferences>,
}

impl HostProjectMemorySource {
    pub fn new(preferences: Arc<HostPreferences>) -> Self {
        Self { preferences }
    }
}

#[async_trait]
impl ProjectMemorySource for HostProjectMemorySource {
    async fn read(&self, session: &SessionId) -> Result<HostMemory, String> {
        let workspace = self
            .preferences
            .context
            .workspace_ref(session.as_str())
            .ok_or_else(|| "the session is not open in this agent".to_owned())?;
        Ok(self.preferences.answer(session, &workspace).await?.memory)
    }

    fn forget(&self, session: &SessionId) {
        self.preferences.forget(session);
    }
}

#[async_trait]
impl SubagentConfigSource for HostSubagentConfig {
    async fn read(&self, session: &SessionId) -> Result<Option<SubagentSnapshot>, String> {
        let workspace = self
            .preferences
            .context
            .workspace_ref(session.as_str())
            .ok_or_else(|| "the session is not open in this agent".to_owned())?;
        if !self.offered(session, &workspace).await? {
            return Ok(None);
        }
        let params = json!({"sessionId": session.as_str(), "workspace": workspace});
        let result = self
            .preferences
            .ask(READ, &params)
            .await?
            .map_err(|(code, message)| {
                format!("{READ} failed (JSON-RPC error {code}: {message})")
            })?;
        Inbound::get()
            .reply(READ, &result)
            .map_err(|error| format!("invalid {READ} reply: {error}"))?;
        snapshot(&result).map(Some)
    }

    fn forget(&self, session: &SessionId) {
        self.preferences.forget(session);
    }
}

/// A validated reply as the snapshot (rule 8).
fn snapshot(result: &Value) -> Result<SubagentSnapshot, String> {
    if result["kind"] != "ready" {
        return Ok(SubagentSnapshot::BuiltInFallback);
    }
    let profiles = result["profiles"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(profile)
        .collect::<Result<_, _>>()?;
    let overrides = &result["builtInModelSelectionOverrides"];
    Ok(SubagentSnapshot::Ready {
        profiles,
        explore: selection(&overrides["Explore"])?,
        general_purpose: selection(&overrides["general-purpose"])?,
        // Upstream 4.1.2: absent when the Host's list is empty; the inbound check already refused other values.
        inherit_parent: inherit_parent(&result["builtInModelInheritParent"]),
        plugins: result["pluginAgentModelSelectionOverrides"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| match selection(value) {
                Ok(found) => found.map(|found| Ok((key.clone(), found))),
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<_, _>>()?,
    })
}

/// Node `builtInModelInheritParent`: the built-in agent types that follow the parent's model, each once.
fn inherit_parent(value: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

fn profile(value: &Value) -> Result<SubagentProfile, String> {
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
    let names = |key: &str| {
        value[key].as_array().map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
    };
    let source = match value["source"].as_str() {
        Some("user") => ProfileSource::User,
        Some("project") => ProfileSource::Project,
        // The schema's refinement (not representable in JSON Schema): the Host never sends built-in profiles.
        _ => {
            return Err(format!(
                "invalid {READ} reply: the profile {:?} is not a user or project profile",
                text("name")
            ));
        }
    };
    Ok(SubagentProfile {
        name: text("name"),
        description: text("description"),
        source,
        system_prompt: text("systemPrompt"),
        selection: selection(&value["modelSelection"])?,
        tools: names("tools"),
        disallowed_tools: names("disallowedTools").unwrap_or_default(),
        // Node's schema has no upper bound: a larger limit stays a limit (the largest), never "unlimited".
        max_turns: value["maxTurns"]
            .as_u64()
            .map(|turns| u32::try_from(turns).unwrap_or(u32::MAX)),
        background: value["background"] == true,
        inject_agents_md: value["injectAgentsMd"] != false,
        mcp_servers: names("mcpServers"),
        skills: names("skills"),
        memory: value["memory"]
            .as_str()
            .and_then(rust_cli_kernel_api::subagent_config::AgentMemoryScope::from_name),
        permission_mode: value["permissionMode"]
            .as_str()
            .and_then(PermissionMode::from_cli_choice),
    })
}

/// Node `modelSelectionSchema`: each string is trimmed and must then be non-empty (`trim().min(1)`), or the whole
/// reply fails to parse. JSON Schema cannot say "non-empty after trimming", so the inbound check lets it through.
fn selection(value: &Value) -> Result<Option<ModelSelection>, String> {
    let (Some(provider), Some(model)) = (value["providerId"].as_str(), value["modelId"].as_str())
    else {
        return Ok(None);
    };
    let level = value["options"]["reasoningLevel"].as_str();
    for (field, text) in [
        ("providerId", Some(provider)),
        ("modelId", Some(model)),
        ("options.reasoningLevel", level),
    ] {
        if text.is_some_and(|text| text.trim().is_empty()) {
            return Err(format!(
                "invalid {READ} reply: a model selection has a blank {field}"
            ));
        }
    }
    let mut selection = ModelSelection::new(provider.trim(), model.trim());
    selection.reasoning = level.map(|level| level.trim().to_owned());
    Ok(Some(selection))
}

#[cfg(test)]
#[path = "subagent_config_tests.rs"]
mod tests;
