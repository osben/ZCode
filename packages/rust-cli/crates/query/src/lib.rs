//! 主循环（docs/specs/rust-cli/README.md §3）。
//!
//! 包括 transition 状态机、流式工具执行器（tool_use 块
//! 结束就开工、按输入判定并发、结果顺序、Bash 出错不取消其余调用、按中止原因回填）、恢复分支、
//! 中途输入、发给模型前的消息整理。
//!
//! 只依赖 kernel-api 的端口与编排 trait；实现由 runtime 注入。消息、操作意图都经 [`RunSink`]
//! 提交，提交成功后才继续（提交屏障）。
//!
//! 已实现：文本回路、工具执行器与中断语义。恢复分支、自动压缩、Stop hooks、中途输入属于
//! 工作线 L1 的后续步骤。

mod agent_run;
mod assembler;
mod compaction;
// Classifier for `v4/conversation/contextComposition`; its consumer (the protocol handler) follows in the next PR.
pub mod composition;
mod defaults;
mod deferred;
mod deferred_call;
mod executor;
mod goal;
mod limits;
mod machines;
#[cfg(test)]
mod mcp_support_tests;
mod mcp_wait;
mod normalize;
mod output_budget;
mod pairing;
mod reasoning_origin;
mod recovery;
mod request;
mod respond;
mod run;
mod step;
mod stop_hooks;
mod texts;

pub use agent_run::{AgentMessage, AgentReply, AgentRun, AgentRunSpec};
pub use deferred::{session_setting, step_tool_search};
/// Fork (desktop App): the transcript the goal completion verifier reads (as the stop-time `/goal` evaluation).
pub use limits::{RequestLimits, StopContinuations, ThinkingTokens, ToolHookContexts};

/// `/context` 的消息估算（docs/specs/rust-cli/context-usage.md §3 i）：与主循环相同的规范化（对话中间的
/// system 消息按生效配置保留或降级，`configured` 答不出时按模型卡片，model.md §11），不带每轮 effort。
///
/// 修改（工作线 F93，用户决定 2026-10-24）：`/context` 只用本地估算、不发 count_tokens，F89 为计数请求加的 ToolSearch
/// 参数（历史里的 `tool_reference` 先经主请求的降级函数，端点才认）随之删掉。
pub fn api_messages<'a>(
    messages: impl IntoIterator<Item = &'a rust_cli_kernel_api::message::Message>,
    model: &str,
    configured: Option<bool>,
) -> Vec<rust_cli_kernel_api::model::ApiMessage> {
    let options = normalize::NormalizeOptions {
        system_turns: rust_cli_prompts::models::mid_conversation_system(model, configured),
        turn_effort: None,
        // 缓存断点与主循环相同（摘要请求才前移一条，compact.md）。
        skip_cache_write: false,
        // Fork: the `/context` estimate keeps the merged layout (token counts barely differ).
        separate_user_messages: false,
    };
    normalize::normalize(messages, &options)
}

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::clock::Ids;
use rust_cli_kernel_api::env::Operations;
use rust_cli_kernel_api::env::WorkspaceRef;
use rust_cli_kernel_api::env_registry::EnvironmentRegistry;
use rust_cli_kernel_api::ids::{AgentId, RunId, SessionId};
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::model::{ApiMessage, ModelPort, ModelSelection};
use rust_cli_kernel_api::orchestration::{
    Compactor, ContextBuilder, HookRunner, QueryError, QueryRequest, QueryRunner, QueryStop,
    RunSink, RunView, ToolExecutor, ToolRegistry,
};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::store::ArtifactStore;

/// 主循环用到的能力，由 runtime 注入。
#[derive(Clone)]
pub struct QueryParts {
    pub model: Arc<dyn ModelPort>,
    pub context: Arc<dyn ContextBuilder>,
    pub tools: Arc<dyn ToolRegistry>,
    pub executor: Arc<dyn ToolExecutor>,
    pub compactor: Arc<dyn Compactor>,
    pub hooks: Arc<dyn HookRunner>,
    pub ids: Arc<dyn Ids>,
    /// 模型请求与工具调用的计时（docs/specs/rust-cli/usage.md §1）：计时只在这里读时钟。
    pub clock: Arc<dyn rust_cli_kernel_api::clock::Clock>,
    /// 执行环境的注册表（R3，remote-exec.md §20.5、§20.6）：工具调用缺省在它的主 env 上执行（按调用的 `machine` 换，
    /// §15.8.1），controller 的服务（WebFetch）也从它取；连上的远端机器决定工具定义里的 `machine` 参数；子代理的缺省机器
    /// 从这里取。工作线 F131：以前另存一份主 env 与 controller 的服务，与注册表给的是同一份。
    pub machines: Arc<dyn EnvironmentRegistry>,
    pub artifacts: Arc<dyn ArtifactStore>,
    /// 操作上下文的工厂：执行环境的当前实例（本地是进程 uuid）与 `ids`（F134：以前另带一个 `generation`）。
    pub operations: Operations,
    /// 非交互会话（`-p`）：主线程的断流续写只在这时进行。
    pub non_interactive: bool,
    /// 入口按环境变量给的输出上限与 thinking 开关（query.md §1.5，修复线 F42）。
    pub limits: RequestLimits,
    /// 每个会话最近一次请求的组成（`v4/conversation/contextComposition`）：主循环在组好请求后写，runtime 读。
    pub compositions: Arc<rust_cli_kernel_api::context_composition::CompositionStore>,
    /// Fork (desktop): the Host's per-session tool-search mode (specs/fork-rust-tool-search-mode.md). With it, every
    /// consumer reads the session's value and the process `limits.tool_search` is not consulted; None (TUI, `-p`) keeps the
    /// process setting.
    pub tool_search_modes: Option<Arc<rust_cli_kernel_api::tool_search_mode::ToolSearchModes>>,
    /// Fork (specs/fork-rust-project-memory.md, slice 2): the Host's per-session project memory values. The main loop asks
    /// them again before its first request when the open's own read failed; None (TUI, `-p`) has no Host switch.
    pub project_memory: Option<Arc<rust_cli_kernel_api::project_memory::ProjectMemoryGates>>,
}

/// 一次运行内不变的上下文。
pub(crate) struct RunScope {
    pub(crate) session: SessionId,
    pub(crate) run: RunId,
    pub(crate) workspace: WorkspaceRef,
    pub(crate) agent: Option<AgentId>,
    pub(crate) mode: PermissionMode,
    /// 这次运行的缺省机器（主 env 或子代理派生时的机器；R3，remote-exec.md §20.6）：取自请求，一次运行里不变。
    pub(crate) default_machine: rust_cli_kernel_api::ids::MachineName,
    /// Fork: the request's `inject_agents_md`, for the run's context requests and its compaction.
    pub(crate) inject_agents_md: bool,
    pub(crate) abort: Abort,
    pub(crate) sink: Arc<dyn RunSink>,
    pub(crate) parts: QueryParts,
    /// 本次运行里等满过预算的 MCP 服务器（直接调用连接中服务器的工具，ext.md §3.8）。
    pub(crate) exhausted: mcp_wait::Exhausted,
    /// Fork (slice 3 layer B): the ticket of the off-peak run this run belongs to; None for every other run.
    pub(crate) off_peak_ticket: Option<rust_cli_kernel_api::off_peak_ticket::TicketSource>,
    /// Fork (slice 3 layer B): the user took the off-peak run over and this run moved to their model, so its requests
    /// no longer carry the ticket (see [`RunScope::user_took_over`]).
    pub(crate) off_peak_left: std::sync::atomic::AtomicBool,
    /// Fork (project memory, slice 4): where the loop reports the model it moved to when the user took the run over.
    pub(crate) taken_over_model: Option<rust_cli_kernel_api::orchestration::TakenOverModel>,
    /// Workflow: the workflow run this run's model requests are admitted under (a workflow actor's); None otherwise.
    pub(crate) admission_run: Option<rust_cli_kernel_api::ids::WorkflowRunId>,
}

impl RunScope {
    /// 一次运行的上下文：会话、运行、工作区、子代理、模式与缺省机器取自请求。
    pub(crate) fn new(
        request: &QueryRequest,
        sink: Arc<dyn RunSink>,
        parts: QueryParts,
        abort: Abort,
    ) -> Self {
        Self {
            session: request.session.clone(),
            run: request.run.clone(),
            workspace: request.workspace.clone(),
            agent: request.agent.clone(),
            mode: request.mode,
            default_machine: request.default_machine.clone(),
            inject_agents_md: request.inject_agents_md,
            abort,
            sink,
            parts,
            exhausted: Default::default(),
            off_peak_ticket: None,
            off_peak_left: std::sync::atomic::AtomicBool::new(false),
            taken_over_model: request.taken_over_model.clone(),
            admission_run: request.admission_run.clone(),
        }
    }

    /// The ticket this run's requests go on right now: its own, unless the user took the run over and the run moved to
    /// their model.
    pub(crate) fn ticket_now(&self) -> Option<rust_cli_kernel_api::off_peak_ticket::TicketSource> {
        self.off_peak_ticket.clone().filter(|_| {
            !self
                .off_peak_left
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }

    /// Fork (slice 3 layer B, Node `refreshOffPeakTurnAfterTakeover`): the model the user took this run's off-peak
    /// run over with, the first time it is asked after they did. From then on the run's requests carry no ticket.
    /// Called once per request round, so the new model applies at a request boundary, never inside a request.
    pub(crate) fn user_took_over(&self) -> Option<ModelSelection> {
        use std::sync::atomic::Ordering;
        if self.off_peak_left.load(Ordering::Acquire) {
            return None;
        }
        let selection = self.off_peak_ticket.as_ref()?.0.user_selection()?;
        self.off_peak_left.store(true, Ordering::Release);
        Some(selection)
    }

    /// 会话现在的状态：输出端的一次读取（同一时刻的值，工作线 F134）。会话 actor 是唯一 owner，工具改过的模式与工作目录
    /// 在同一回合里立即生效（docs/specs/rust-cli/tools-more.md §2.3、§11.4）；输出端不持有会话的状态时用请求里的模式与
    /// 工作区、缺省的计划模式标志，没有主模型与目标（context.md §13.4）。
    pub(crate) async fn view(&self) -> RunView {
        self.sink
            .view()
            .await
            // Without session state there is no plan flag either: the request's mode is both the effective and the
            // base mode (`RunView::new`).
            .unwrap_or_else(|| RunView::new(self.mode, self.workspace.clone()))
    }
}

pub struct QueryLoop {
    parts: QueryParts,
    /// Fork: the Host's off-peak port, which resolves an off-peak run's ticket (specs/fork-rust-automations.md,
    /// slice 3 layer B). None outside the desktop Host.
    off_peak: Option<Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>>,
}

impl QueryLoop {
    pub fn new(parts: QueryParts) -> Self {
        Self {
            parts,
            off_peak: None,
        }
    }

    /// Fork: gives the run loop the off-peak port that resolves an off-peak run's ticket.
    pub fn with_off_peak(
        mut self,
        port: Option<Arc<dyn rust_cli_kernel_api::off_peak::OffPeakPort>>,
    ) -> Self {
        self.off_peak = port;
        self
    }

    pub fn parts(&self) -> &QueryParts {
        &self.parts
    }
}

#[async_trait]
impl QueryRunner for QueryLoop {
    async fn run(
        &self,
        request: QueryRequest,
        sink: Arc<dyn RunSink>,
        abort: Abort,
    ) -> Result<QueryStop, QueryError> {
        let mut scope = RunScope::new(&request, sink, self.parts.clone(), abort);
        // Fork (slice 3 layer B): a request that was bound by its owner carries its ticket (a subagent's binding, the
        // main turn's compaction); the main turn of an off-peak run finds its own by its execution. Nothing else is on
        // a ticket, and a subagent never looks one up here: its model and ticket were chosen together at its start.
        scope.off_peak_ticket = request.off_peak_ticket.clone().or_else(|| {
            matches!(
                request.source,
                rust_cli_kernel_api::model::QuerySource::MainThread
            )
            .then(|| request.off_peak_execution.as_deref())
            .flatten()
            .and_then(|execution| self.off_peak.as_ref()?.ticket(&request.session, execution))
        });
        run::run(Arc::new(scope), request).await
    }

    fn transcript(
        &self,
        history: &[Message],
        selection: &ModelSelection,
        mid_system: Option<bool>,
    ) -> Vec<ApiMessage> {
        goal::transcript(history, selection, mid_system)
    }
}
