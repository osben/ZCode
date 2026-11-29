//! Fork (specs/fork-rust-project-memory.md, slice 4): the runtime side of the project memory agent.
//!
//! [`MemoryAgents`] implements the kernel-api port the session actor starts runs through. One run: the extraction prompt (manifest,
//! override, message count) and the loop of the memory crate over a [`RunHost`]. The run works on a copy of Main's read state and in
//! the directory captured at scheduling (query's `IsolatedFiles`), so nothing it does reaches Main. The host builds
//! every request through query's [`AgentRun`] (Main's renderer) and runs the allowed calls through a pipeline of its own: the
//! memory agent's gate, no hooks, and a sink that answers no question. Node runs them in yolo mode with a broker that denies every
//! ask; here the gate allows exactly what the policy allows and denies the rest, which is the same set.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{MessageId, SessionId};
use rust_cli_kernel_api::incognito::{IncognitoKey, IncognitoProfiles};
use rust_cli_kernel_api::memory_agent::{
    ExtractionJob, ExtractionOutcome, ProjectMemoryAgents, ReadStateCopy, UsageSink,
};
use rust_cli_kernel_api::memory_files::MemoryFileRoots;
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{ModelError, ModelRequest, QuerySource};
use rust_cli_kernel_api::orchestration::IsolatedFiles;
use rust_cli_kernel_api::orchestration::PermissionGate;
use rust_cli_kernel_api::permission::PermissionDecision;
use rust_cli_kernel_api::provider::{ModelDirectory, auxiliary_selection};
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::tool::{Tool, ToolUseContext};
use rust_cli_memory::{
    AgentCall, AgentHost, Ending, Executed, Reply, build_extraction_prompt, load_memory_overrides,
    run_agent_loop, scan_manifest,
};
use rust_cli_policy::memory_agent::{AgentScope, Verdict, evaluate_agent_call};
use rust_cli_query::{AgentRun, AgentRunSpec, QueryLoop};
use rust_cli_tools::ReadFileState;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Node `EXTRACTION_MAX_TURNS`.
const MAX_REQUESTS: usize = 5;
/// Main's catalog without it: the memory agent's policy has no use for it and a historical reference is projected away.
pub(crate) const EXCLUDED_TOOL: &str = "ToolSearch";
const SOURCE: SideSource = SideSource::ProjectMemoryExtract;

pub(crate) struct MemoryAgents {
    pub(crate) query: Arc<QueryLoop>,
    pub(crate) roots: Arc<dyn MemoryFileRoots>,
    pub(crate) directory: Option<Arc<dyn ModelDirectory>>,
    pub(crate) read_files: Arc<ReadFileState>,
    /// Counts the read-state copies, so every run has a key of its own.
    pub(crate) copies: AtomicU64,
    /// Incognito profiles: a session without `systemPromptOverrides` reads no override file.
    pub(crate) incognito: IncognitoProfiles,
    /// The user's home for the `memory-extraction` override file; None reads none.
    pub(crate) home: Option<PathBuf>,
    pub(crate) environments: Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>,
    /// Slice 5: what the manual `/dream` needs beyond the extraction; None offers no dream.
    pub(crate) dream: Option<crate::memory_dream::DreamSupport>,
}

#[async_trait]
impl ProjectMemoryAgents for MemoryAgents {
    async fn root(&self, session: &SessionId) -> Option<String> {
        self.roots.root(session).await
    }

    fn copy_read_state(&self, session: &SessionId) -> ReadStateCopy {
        let key = SessionId::new(format!(
            "{session}/memory-agent-{}",
            self.copies.fetch_add(1, Ordering::Relaxed)
        ));
        self.read_files.fork_pinned(session, &key);
        let read_files = self.read_files.clone();
        ReadStateCopy::new(key, move |key| read_files.forget(key))
    }

    async fn dream_admit(
        &self,
        session: &SessionId,
        running_here: bool,
    ) -> rust_cli_kernel_api::dream::DreamAdmission {
        self.admit_dream(session, running_here).await
    }

    async fn dream_abandon(&self, slot: rust_cli_kernel_api::dream::DreamSlot) {
        self.abandon_dream(slot).await;
    }

    async fn dream_run(
        &self,
        job: rust_cli_kernel_api::memory_agent::DreamJob,
        slot: rust_cli_kernel_api::dream::DreamSlot,
        progress: Arc<dyn rust_cli_kernel_api::memory_agent::DreamProgress>,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> rust_cli_kernel_api::dream::DreamOutcome {
        self.run_dream(job, slot, progress, usage, cancel).await
    }

    async fn extract(
        &self,
        job: ExtractionJob,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> ExtractionOutcome {
        let root = job.root.clone();
        // Node `runtime.workingDirectory` at scheduling: the policy and the tools resolve relative paths against the same value.
        let working_directory = job.working_directory.clone();
        let (selection, max_tokens) =
            auxiliary_selection(self.directory.as_deref(), job.selection.clone()).await;
        let spec = AgentRunSpec {
            session: job.session.clone(),
            run: job.run.clone(),
            view: job.view.clone(),
            selection: selection.clone(),
            source: QuerySource::Side(SOURCE),
            max_tokens,
            excluded_tools: vec![EXCLUDED_TOOL.to_owned()],
            skip_transcript: true,
            files: IsolatedFiles {
                read_state: job.read_state.key().clone(),
                working_directory: EnvPath::new(working_directory.clone()),
            },
        };
        let pipeline = Arc::new(
            rust_cli_tools::Pipeline::new(
                Arc::new(MemoryAgentGate {
                    root: root.clone(),
                    working_directory: working_directory.clone(),
                }),
                Arc::new(Unhooked),
            )
            .with_machines(self.environments.clone()),
        );
        let run = self.query.agent_run(spec, pipeline).await;
        let manifest = scan_manifest(Path::new(&root)).await;
        if cancel.is_cancelled() {
            return ExtractionOutcome::Aborted;
        }
        // An incognito profile without `systemPromptOverrides` ignores the override files (Node drops them from the config).
        let overrides_allowed = !self
            .incognito
            .excludes(&job.session, IncognitoKey::SystemPromptOverrides);
        let overrides = match (&self.home, overrides_allowed) {
            (Some(home), true) => load_memory_overrides(home).await.extraction,
            _ => None,
        };
        let prompt = build_extraction_prompt(&manifest, job.message_count, overrides.as_deref());
        let mut entries = job.history;
        entries.push(Message::User(UserMessage {
            id: run.message_id(),
            content: vec![ContentBlock::Text { text: prompt }],
            origin: UserOrigin::Human,
            intent: None,
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
        }));
        let host = RunHost {
            run,
            usage,
            selection,
            source: SOURCE,
        };
        let scope = AgentScope {
            root: &root,
            working_directory: &working_directory,
        };
        let ending = run_agent_loop(&host, entries, MAX_REQUESTS, &scope, &cancel).await;
        match ending {
            Ending::Finished { .. } => ExtractionOutcome::Success,
            Ending::Aborted => ExtractionOutcome::Aborted,
            Ending::Failed(reason) => {
                tracing::warn!(
                    event = "memory.extraction.failed",
                    session = %job.session,
                    reason = %reason,
                    "the memory extraction failed"
                );
                ExtractionOutcome::Error
            }
        }
    }
}

/// What the loop needs of one run.
pub(crate) struct RunHost {
    pub(crate) run: AgentRun,
    pub(crate) usage: Arc<dyn UsageSink>,
    pub(crate) selection: rust_cli_kernel_api::model::ModelSelection,
    /// The side source the requests and their usage rows carry.
    pub(crate) source: SideSource,
}

#[async_trait]
impl AgentHost for RunHost {
    async fn render(&self, entries: &[Message]) -> Result<ModelRequest, String> {
        self.run
            .render(entries)
            .await
            .map_err(|error| error.to_string())
    }

    async fn generate(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<Reply, ModelError> {
        let done = self.run.generate(request, cancel).await;
        let (status, error) = match &done.reply {
            Ok(_) => (CallStatus::Completed, None),
            Err(_) if cancel.is_cancelled() => (CallStatus::Cancelled, None),
            Err(error) => (CallStatus::Error, Some(error.clone())),
        };
        let mut call = ModelCall::new(
            self.run.message_id(),
            QuerySource::Side(self.source),
            self.selection.clone(),
            done.started_ms,
            done.completed_ms,
            status,
        );
        call.retries = done.retries;
        call.error = error;
        if let Ok(message) = &done.reply {
            call.stop_reason = message.stop_reason;
            call.tool_calls = u32::try_from(
                message
                    .content
                    .iter()
                    .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
                    .count(),
            )
            .unwrap_or(u32::MAX);
            call.usage = Some(message.usage)
                .filter(|usage| *usage != rust_cli_kernel_api::message::Usage::default());
        }
        // The row is written before anything else looks at the reply: a later close must not erase a paid request.
        self.usage.record(call).await;
        done.reply.map(|message| Reply {
            content: message.content,
            model: message.model,
            stop_reason: message.stop_reason,
            usage: Some(message.usage),
        })
    }

    fn knows(&self, tool: &str) -> bool {
        self.run.has_tool(tool)
    }

    async fn execute(&self, calls: Vec<AgentCall>, cancel: &CancellationToken) -> Vec<Executed> {
        let calls = calls
            .into_iter()
            .map(|call| (call.id, call.name, call.input))
            .collect();
        self.run
            .execute(calls, cancel)
            .await
            .into_iter()
            .map(|(id, execution)| Executed {
                id,
                output: execution.output,
                after: execution.after,
            })
            .collect()
    }

    fn message_id(&self) -> MessageId {
        self.run.message_id()
    }
}

/// The memory agent's permission gate: the policy of its loop, checked again where the call is admitted.
pub(crate) struct MemoryAgentGate {
    pub(crate) root: String,
    pub(crate) working_directory: String,
}

#[async_trait]
impl PermissionGate for MemoryAgentGate {
    async fn decide(
        &self,
        tool: &dyn Tool,
        input: &Value,
        _context: &ToolUseContext,
    ) -> PermissionDecision {
        let scope = AgentScope {
            root: &self.root,
            working_directory: &self.working_directory,
        };
        match evaluate_agent_call(tool.name(), input, true, &scope) {
            Verdict::Allowed => PermissionDecision::Allow {
                updated_input: None,
            },
            Verdict::Denied(message) => PermissionDecision::Deny { message },
        }
    }

    async fn local_rules_committed(&self, _workspace: &WorkspaceRef) {}

    async fn check_rules(
        &self,
        _tool: &dyn Tool,
        _input: &Value,
        _context: &ToolUseContext,
    ) -> Option<PermissionDecision> {
        None
    }
}

/// The memory agent runs no hooks.
pub(crate) struct Unhooked;

#[async_trait]
impl rust_cli_kernel_api::orchestration::HookRunner for Unhooked {
    async fn run(
        &self,
        _event: rust_cli_kernel_api::orchestration::HookEvent,
        _cancel: CancellationToken,
    ) -> rust_cli_kernel_api::orchestration::HookOutcome {
        rust_cli_kernel_api::orchestration::HookOutcome::default()
    }

    fn has_hooks(
        &self,
        _event: rust_cli_kernel_api::orchestration::HookEventName,
        _workspace: &WorkspaceRef,
    ) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "memory_agent_tests.rs"]
pub(crate) mod tests;
