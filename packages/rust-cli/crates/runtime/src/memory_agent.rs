//! Fork (specs/fork-rust-project-memory.md, slice 4): the runtime side of the project memory agent.
//!
//! [`MemoryAgents`] implements the kernel-api port the session actor starts runs through. One run: the extraction prompt (manifest,
//! override, message count), the loop of the memory crate over a [`RunHost`], and the clean-up of Main's read state. The host builds
//! every request through query's [`AgentRun`] (Main's renderer) and runs the allowed calls through a pipeline of its own: the
//! memory agent's gate, no hooks, and a sink that answers no question. Node runs them in yolo mode with a broker that denies every
//! ask; here the gate allows exactly what the policy allows and denies the rest, which is the same set.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use rust_cli_kernel_api::env::WorkspaceRef;
use rust_cli_kernel_api::ids::{MachineName, MessageId, SessionId};
use rust_cli_kernel_api::memory_agent::{
    ExtractionJob, ExtractionOutcome, ProjectMemoryAgents, UsageSink,
};
use rust_cli_kernel_api::memory_files::MemoryFileRoots;
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{ModelError, ModelRequest, QuerySource};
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
use rust_cli_tools::file_state::{FileKey, FileState};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Node `EXTRACTION_MAX_TURNS`.
const MAX_REQUESTS: usize = 5;
/// Main's catalog without it: the memory agent's policy has no use for it and a historical reference is projected away.
const EXCLUDED_TOOL: &str = "ToolSearch";
const SOURCE: SideSource = SideSource::ProjectMemoryExtract;

pub(crate) struct MemoryAgents {
    pub(crate) query: Arc<QueryLoop>,
    pub(crate) roots: Arc<dyn MemoryFileRoots>,
    pub(crate) directory: Option<Arc<dyn ModelDirectory>>,
    pub(crate) read_files: Arc<ReadFileState>,
    /// The user's home for the `memory-extraction` override file; None reads none.
    pub(crate) home: Option<PathBuf>,
    pub(crate) environments: Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>,
}

#[async_trait]
impl ProjectMemoryAgents for MemoryAgents {
    async fn root(&self, session: &SessionId) -> Option<String> {
        self.roots.root(session).await
    }

    async fn extract(
        &self,
        job: ExtractionJob,
        usage: Arc<dyn UsageSink>,
        cancel: CancellationToken,
    ) -> ExtractionOutcome {
        let root = job.root.clone();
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
        };
        let working_directory = job.view.workspace.root.as_str().to_owned();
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
        let overrides = match &self.home {
            Some(home) => load_memory_overrides(home).await.extraction,
            None => None,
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
            guard: ReadStateGuard::new(
                self.read_files.clone(),
                job.session.clone(),
                working_directory.clone(),
            ),
        };
        let scope = AgentScope {
            root: &root,
            working_directory: &working_directory,
        };
        let ending = run_agent_loop(&host, entries, MAX_REQUESTS, &scope, &cancel).await;
        // The agent worked on Main's read state; give it back whatever the run changed, even when it ended early.
        host.guard.restore();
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

/// Main's read state during a run. Node gives the agent a copy, so the agent's reads and writes never reach Main's. The tools here
/// share the session's one table, so the guard remembers Main's entry of each file the run names (just before the first call that
/// does) and puts it back at the end: Main's own record comes back, or goes when Main had none.
struct ReadStateGuard {
    read_files: Arc<ReadFileState>,
    session: SessionId,
    working_directory: String,
    touched: Mutex<HashMap<String, Option<FileState>>>,
}

impl ReadStateGuard {
    fn new(read_files: Arc<ReadFileState>, session: SessionId, working_directory: String) -> Self {
        Self {
            read_files,
            session,
            working_directory,
            touched: Mutex::default(),
        }
    }

    fn note(&self, calls: &[AgentCall]) {
        let style = rust_cli_kernel_api::env_files::PathStyle::infer(&self.working_directory);
        let machine = MachineName::primary();
        let mut touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
        for call in calls {
            if !matches!(call.name.as_str(), "Read" | "Write" | "Edit") {
                continue;
            }
            let Some(path) = call.input.get("file_path").and_then(Value::as_str) else {
                continue;
            };
            let resolved = if style.is_absolute(path) {
                style.normalize(path)
            } else {
                style.normalize(&style.join(&self.working_directory, &[path]))
            };
            touched
                .entry(resolved.clone())
                .or_insert_with(|| self.read_files.get_at(&self.session, &machine, &resolved));
        }
    }

    fn restore(&self) {
        let machine = MachineName::primary();
        let touched =
            std::mem::take(&mut *self.touched.lock().unwrap_or_else(PoisonError::into_inner));
        for (path, before) in touched {
            match before {
                Some(state) => self
                    .read_files
                    .set_at(&self.session, &machine, &path, state),
                None => self
                    .read_files
                    .remove_at(&self.session, &FileKey::new(machine.clone(), &path)),
            }
        }
    }
}

/// What the loop needs of one run.
struct RunHost {
    run: AgentRun,
    usage: Arc<dyn UsageSink>,
    selection: rust_cli_kernel_api::model::ModelSelection,
    guard: ReadStateGuard,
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
            QuerySource::Side(SOURCE),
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
        self.guard.note(&calls);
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
struct MemoryAgentGate {
    root: String,
    working_directory: String,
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
struct Unhooked;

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
mod tests;
