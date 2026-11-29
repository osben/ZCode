//! Fork (specs/fork-rust-project-memory.md, slice 4): one run of the project memory agent, on Main's own request assembly.
//!
//! Node renders every request of the memory agent with Main's renderer, so the first one has Main's system, context prefix, history
//! and tool catalog, and only the prompt is new. This does the same: the request goes through the function the main loop uses
//! ([`crate::request::assemble`]), with the session's view taken when the turn ended instead of a live sink, `ToolSearch` left out of
//! the catalog, the lowest reasoning level, the auxiliary output limit, no streaming and no model trace. The tools run through a
//! pipeline the caller gives (the memory agent's own gate, no hooks), with a sink that answers no question.
//!
//! Nothing is committed anywhere: the entries of the run live in the caller, and the sink drops every event.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::join_all;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::ids::{RunId, SessionId, ToolUseId};
use rust_cli_kernel_api::message::{ContentBlock, Message, StopReason, Usage};
use rust_cli_kernel_api::model::{
    ModelError, ModelNotice, ModelRequest, ModelSelection, ModelStreamItem, QuerySource,
};
use rust_cli_kernel_api::orchestration::{
    Absorbed, InteractionAnswer, InteractionRequest, Interactions, IsolatedFiles,
    OrchestrationError, QueryError, QueryEvent, QueryRequest, RunSink, RunView, SessionOps,
    ToolExecution, ToolExecutor,
};
use rust_cli_kernel_api::store::StoreError;
use rust_cli_kernel_api::tool::Tool;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::assembler::Assembler;
use crate::request::{assemble, orchestration};
use crate::step::StepTools;
use crate::{QueryLoop, RunScope};

/// What a run needs that the loop does not hold.
pub struct AgentRunSpec {
    pub session: SessionId,
    /// The run of the turn that just ended: the request headers and the agent catalog's once-per-run read use it.
    pub run: RunId,
    /// The session as the turn left it.
    pub view: RunView,
    /// The model of the turn with the lowest reasoning level of its card.
    pub selection: ModelSelection,
    /// The name the requests go out under.
    pub source: QuerySource,
    pub max_tokens: u32,
    /// The run's own read state and working directory (see [`IsolatedFiles`]).
    pub files: IsolatedFiles,
    /// Tools of Main's catalog the agent does not get (`ToolSearch`).
    pub excluded_tools: Vec<String>,
    /// The requests leave no model-io record (the extraction's do not; the dream's do).
    pub skip_transcript: bool,
}

/// One whole reply and when it started and ended.
pub struct AgentReply {
    pub started_ms: u64,
    pub completed_ms: u64,
    /// Provider retries the request needed.
    pub retries: u32,
    pub reply: Result<AgentMessage, ModelError>,
}

/// The assembled message of a reply.
pub struct AgentMessage {
    pub content: Vec<ContentBlock>,
    pub model: String,
    pub stop_reason: Option<StopReason>,
    pub usage: Usage,
}

pub struct AgentRun {
    scope: Arc<RunScope>,
    /// The tools Main sent (the system prompt is built for these names).
    main: StepTools,
    /// The tools the agent's request carries.
    step: StepTools,
    selection: ModelSelection,
    source: QuerySource,
    max_tokens: u32,
    skip_transcript: bool,
}

impl QueryLoop {
    /// Starts a run. The tool catalog is read now, as Node reads Main's at the moment the extraction is scheduled.
    pub async fn agent_run(&self, spec: AgentRunSpec, executor: Arc<dyn ToolExecutor>) -> AgentRun {
        let mut parts = self.parts().clone();
        parts.executor = executor;
        let request = QueryRequest::new(
            spec.session,
            spec.run,
            spec.view.workspace.clone(),
            Vec::new(),
            spec.selection.clone(),
            spec.view.mode,
            spec.source.clone(),
        );
        let scope = Arc::new(RunScope::new(
            &request,
            Arc::new(AgentSink {
                view: spec.view,
                files: spec.files,
            }),
            parts,
            Abort::new(),
        ));
        let main = StepTools::refresh(&scope, &spec.selection).await;
        let tools = main
            .tools
            .iter()
            .filter(|tool| !spec.excluded_tools.iter().any(|name| name == tool.name()))
            .cloned()
            .collect();
        let step = StepTools {
            tools,
            mcp: main.mcp.clone(),
            capabilities: main.capabilities,
        };
        AgentRun {
            scope,
            main,
            step,
            selection: spec.selection,
            source: spec.source,
            max_tokens: spec.max_tokens,
            skip_transcript: spec.skip_transcript,
        }
    }
}

impl AgentRun {
    /// Whether the request's catalog holds the tool.
    pub fn has_tool(&self, name: &str) -> bool {
        self.step.tools.iter().any(|tool| tool.name() == name)
    }

    /// The request for `history` (Main's history plus the run's entries so far). The system is Main's: the context builder is
    /// asked as for a main request, and the announcements it would add are not part of this run.
    pub async fn render(&self, history: &[Message]) -> Result<ModelRequest, QueryError> {
        let scope = &self.scope;
        let request = self
            .main
            .context_request(scope, &self.selection, &QuerySource::MainThread)
            .await;
        let mode = request.mode;
        let context = scope
            .parts
            .context
            .build(request, history)
            .await
            .map_err(orchestration)?;
        let prepared = assemble(
            scope,
            history,
            &self.step,
            (&self.selection, &self.source),
            (context.system, mode),
        )
        .await;
        let mut request = prepared.request;
        request.max_tokens = self.max_tokens;
        request.options.provider_max_output_tokens = Some(self.max_tokens);
        request.options.non_streaming = true;
        request.options.skip_transcript = self.skip_transcript;
        Ok(request)
    }

    /// One non-streaming request, read to its end. A reply the stream did not finish is an error.
    pub async fn generate(&self, request: ModelRequest, cancel: &CancellationToken) -> AgentReply {
        let clock = &self.scope.parts.clock;
        let started_ms = clock.now_ms();
        let mut retries = 0;
        let mut assembler = Assembler::default();
        let mut stream = self
            .scope
            .parts
            .model
            .stream_with_notices(request, cancel.clone());
        let mut failure = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(ModelStreamItem::Notice(ModelNotice::Retrying { .. })) => retries += 1,
                Ok(ModelStreamItem::Notice(_)) => {}
                Ok(ModelStreamItem::Event(event)) => {
                    if let Err(error) = assembler.push(event) {
                        failure = Some(error);
                        break;
                    }
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        let reply = match failure.or_else(|| assembler.incomplete()) {
            Some(error) => Err(error),
            None => {
                let done = assembler.finish();
                Ok(AgentMessage {
                    content: done.content,
                    model: done.model,
                    stop_reason: done.stop_reason,
                    usage: done.usage,
                })
            }
        };
        AgentReply {
            started_ms,
            completed_ms: clock.now_ms(),
            retries,
            reply,
        }
    }

    /// A new message id.
    pub fn message_id(&self) -> rust_cli_kernel_api::ids::MessageId {
        self.scope.parts.ids.message()
    }

    /// Runs the calls as Main's scheduler does: a call that is safe to run beside others runs with the neighbours before it, any
    /// other call alone. Results come back in the calls' order. A call whose tool is gone gets Main's "no such tool" result.
    pub async fn execute(
        &self,
        calls: Vec<(ToolUseId, String, Value)>,
        cancel: &CancellationToken,
    ) -> Vec<(ToolUseId, ToolExecution)> {
        let mut done = Vec::new();
        let mut batch = Vec::new();
        for (id, name, input) in calls {
            let tool = self.scope.parts.tools.find_for(&self.scope.session, &name);
            let safe = tool
                .as_ref()
                .is_some_and(|tool| tool.is_concurrency_safe(&input));
            if !safe {
                done.extend(join_all(std::mem::take(&mut batch)).await);
            }
            let run = self.one(id, name, input, tool, cancel);
            if safe {
                batch.push(run);
            } else {
                done.push(run.await);
            }
        }
        done.extend(join_all(batch).await);
        done
    }

    async fn one(
        &self,
        id: ToolUseId,
        name: String,
        input: Value,
        tool: Option<Arc<dyn Tool>>,
        cancel: &CancellationToken,
    ) -> (ToolUseId, ToolExecution) {
        let execution = match tool {
            Some(tool) if !cancel.is_cancelled() => {
                crate::executor::execute(
                    self.scope.clone(),
                    tool,
                    id.clone(),
                    name,
                    input,
                    cancel.child_token(),
                )
                .await
            }
            Some(_) => ToolExecution::output(crate::executor::text_output(
                crate::texts::REJECT_MESSAGE.to_owned(),
            )),
            None => ToolExecution::output(crate::executor::text_output(
                crate::texts::no_such_tool(&name),
            )),
        };
        (id, execution)
    }
}

/// The sink of a run: it answers no question, keeps the session's view the turn left and drops everything else.
struct AgentSink {
    files: IsolatedFiles,
    view: RunView,
}

const NO_QUESTIONS: &str = "The memory agent cannot ask the user";

#[async_trait]
impl Interactions for AgentSink {
    async fn ask(
        &self,
        _request: InteractionRequest,
    ) -> Result<InteractionAnswer, OrchestrationError> {
        Err(OrchestrationError::Failed {
            message: NO_QUESTIONS.to_owned(),
        })
    }

    async fn cancel_ask(&self, _tool_use: &ToolUseId) {}

    fn lasting(&self) -> Option<Arc<dyn Interactions>> {
        None
    }
}

fn unsupported(what: &str) -> OrchestrationError {
    OrchestrationError::Unsupported {
        what: what.to_owned(),
    }
}

#[async_trait]
impl SessionOps for AgentSink {
    fn isolated_files(&self) -> Option<IsolatedFiles> {
        Some(self.files.clone())
    }

    async fn view(&self) -> Option<RunView> {
        Some(self.view.clone())
    }

    async fn owner_session(&self, session: &SessionId) -> SessionId {
        session.clone()
    }

    async fn conversation(&self) -> Option<Vec<Message>> {
        None
    }

    async fn set_plan(&self, _enabled: bool) -> Result<(), OrchestrationError> {
        Err(unsupported("changing plan mode in a memory agent run"))
    }

    async fn set_workspace(
        &self,
        _root: rust_cli_kernel_api::env::EnvPath,
    ) -> Result<(), OrchestrationError> {
        Err(unsupported(
            "changing the working directory in a memory agent run",
        ))
    }

    async fn freeze_title(&self, _title: String) {}

    async fn arm_monitor(
        &self,
        _monitor: rust_cli_kernel_api::monitor::MonitorArmed,
        _events: rust_cli_kernel_api::machine::CommandEvents,
    ) -> Result<(), OrchestrationError> {
        Err(unsupported("monitors in a memory agent run"))
    }
}

#[async_trait]
impl RunSink for AgentSink {
    async fn commit_message(&self, _message: Message) -> Result<(), StoreError> {
        Ok(())
    }

    async fn emit(&self, _event: QueryEvent) -> bool {
        true
    }

    async fn tool_mutating(&self) {}

    async fn commit_messages(&self, _messages: Vec<Message>) -> Result<(), StoreError> {
        Ok(())
    }

    async fn commit_compaction(
        &self,
        _messages: Vec<Message>,
        _session_start_context: bool,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    async fn commit_metered(
        &self,
        _message: Option<Message>,
        _metered: rust_cli_kernel_api::metering::Metered,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    async fn compact_started(&self, _trigger: rust_cli_kernel_api::message::CompactTrigger) {}

    async fn compact_failed(
        &self,
        _trigger: rust_cli_kernel_api::message::CompactTrigger,
        _message: String,
    ) {
    }

    async fn take_absorbed(&self) -> Vec<Absorbed> {
        Vec::new()
    }

    async fn goal_checked(
        &self,
        _condition: String,
        _verdict: rust_cli_kernel_api::hooks::StopVerdict,
    ) -> Result<Vec<Message>, StoreError> {
        Ok(Vec::new())
    }
}
