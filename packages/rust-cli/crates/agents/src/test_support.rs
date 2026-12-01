//! 测试替身：假的子循环工厂（记录它看到的工具、system 段与请求）、调用工具的父运行。

use rust_cli_base::sync::LockUnpoisoned;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_cli_base::TaskScope;
use rust_cli_base::models::GLM_5_3;
use rust_cli_kernel_api::abort::Abort;
use rust_cli_kernel_api::agents::{SubagentQueries, TaskListStore};
use rust_cli_kernel_api::controller_services::ControllerServices;
use rust_cli_kernel_api::env::{EnvPath, OperationContext, Origin, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, Generation, OperationId, RunId, SessionId};
use rust_cli_kernel_api::machine::MachineEnv;
use rust_cli_kernel_api::message::ToolResultContent;
use rust_cli_kernel_api::message::{AssistantMessage, ContentBlock, Message, StopReason, Usage};
use rust_cli_kernel_api::model::{QuerySource, SystemBlock};
use rust_cli_kernel_api::orchestration::{
    ContextBuilder, ContextRequest, QueryError, QueryRequest, QueryRunner, QueryStop, RunSink,
    ToolRegistry,
};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::store::SessionStore;
use rust_cli_kernel_api::testing::{
    FakeTool, FixedClock, FixedContext, ListTools, MemoryStore, RecordingSink, SequentialIds,
    UnusedEnvironment, controller_services, machine, selection, unsupported_machine,
};
use rust_cli_kernel_api::tool::{Tool, ToolOutput, ToolUseContext, Validation};
use serde_json::Value;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::{Agents, AgentsConfig, AgentsPorts, MemoryTaskLists};

/// 测试内核的执行环境 generation（`AgentsPorts::generation`）。
pub(crate) const GENERATION: &str = "gen_agents_test";

/// 子循环看到的东西。
#[derive(Clone)]
pub(crate) struct Seen {
    pub(crate) tools: Vec<String>,
    pub(crate) system: Vec<SystemBlock>,
    pub(crate) request: QueryRequest,
}

/// 子循环在哪里等（后台场景）；中止时提前返回。
#[derive(Clone)]
pub(crate) enum Gate {
    /// 所有运行共用一个。
    Shared(Arc<Notify>),
    /// 每个子会话一个（嵌套场景：分别放行），见 [`Gates::release`]。
    PerSession(Gates),
}

/// 按子会话的放行信号；先放行后等待也不会丢（`Notify` 存一个许可）。
#[derive(Clone, Default)]
pub(crate) struct Gates(Arc<Mutex<std::collections::HashMap<SessionId, Arc<Notify>>>>);

impl Gates {
    fn of(&self, session: &SessionId) -> Arc<Notify> {
        let mut gates = self.0.lock_unpoisoned();
        gates.entry(session.clone()).or_default().clone()
    }

    pub(crate) fn release(&self, session: &str) {
        self.of(&SessionId::new(session)).notify_one();
    }
}

#[derive(Default)]
pub(crate) struct FakeQueries {
    pub(crate) seen: Arc<Mutex<Vec<Seen>>>,
    pub(crate) gate: Option<Gate>,
    /// 放行后、结束前在“工具边界”取走的通知：(子会话, 通知全文)。
    pub(crate) absorbed: Arc<Mutex<Vec<(SessionId, String)>>>,
    /// 为真时放行后直接结束、没有工具边界（插话与通知都留着）：模拟消息在最后一个工具边界之后才到。
    pub(crate) no_boundary: Arc<std::sync::atomic::AtomicBool>,
}

struct FakeRunner {
    tools: Arc<dyn ToolRegistry>,
    context: Arc<dyn ContextBuilder>,
    seen: Arc<Mutex<Vec<Seen>>>,
    gate: Option<Gate>,
    absorbed: Arc<Mutex<Vec<(SessionId, String)>>>,
    no_boundary: Arc<std::sync::atomic::AtomicBool>,
}

impl SubagentQueries for FakeQueries {
    fn runner(
        &self,
        tools: Arc<dyn ToolRegistry>,
        context: Arc<dyn ContextBuilder>,
    ) -> Arc<dyn QueryRunner> {
        Arc::new(FakeRunner {
            tools,
            context,
            seen: self.seen.clone(),
            gate: self.gate.clone(),
            absorbed: self.absorbed.clone(),
            no_boundary: self.no_boundary.clone(),
        })
    }
}

pub(crate) fn report_message(text: &str) -> Message {
    Message::Assistant(AssistantMessage {
        id: rust_cli_kernel_api::ids::MessageId::new("msg_report"),
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        model: GLM_5_3.to_owned(),
        stop_reason: Some(StopReason::EndTurn),
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 3,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        }),
    })
}

#[async_trait]
impl QueryRunner for FakeRunner {
    fn transcript(
        &self,
        _history: &[rust_cli_kernel_api::message::Message],
        _selection: &rust_cli_kernel_api::model::ModelSelection,
        _mid_system: Option<bool>,
    ) -> Vec<rust_cli_kernel_api::model::ApiMessage> {
        Vec::new()
    }

    async fn run(
        &self,
        request: QueryRequest,
        sink: Arc<dyn RunSink>,
        abort: Abort,
    ) -> Result<QueryStop, QueryError> {
        let context = ContextRequest {
            agent: request.agent.clone(),
            ..ContextRequest::new(
                request.session.clone(),
                request.workspace.clone(),
                request.source.clone(),
                request.mode,
                request.selection.clone(),
            )
        };
        let system = self
            .context
            .build(context, &request.messages)
            .await
            .unwrap()
            .system;
        let tools = self
            .tools
            .tools()
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        let session = request.session.clone();
        self.seen.lock_unpoisoned().push(Seen {
            tools,
            system,
            request,
        });
        // The model request is sent, as the real loop reports it (`respond`).
        sink.request_started().await;
        let gate = match &self.gate {
            Some(Gate::Shared(gate)) => Some(gate.clone()),
            Some(Gate::PerSession(gates)) => Some(gates.of(&session)),
            None => None,
        };
        if let Some(gate) = gate {
            tokio::select! {
                () = gate.notified() => {}
                () = abort.aborted() => return Ok(QueryStop::Aborted),
            }
        }
        // 一个工具边界：取走发给这次运行的插话与通知（query.md §5.1），记下通知。工作线 F134：`RunSink` 只有
        // `take_absorbed`（以前这里只取 `take_notices`，插话留在邮箱）；要插话留着的测试关掉这个边界。
        let absorbed = if self.no_boundary.load(std::sync::atomic::Ordering::SeqCst) {
            Vec::new()
        } else {
            sink.take_absorbed().await
        };
        for item in absorbed {
            if let rust_cli_kernel_api::orchestration::Absorbed::Notice(notice) = item {
                self.absorbed
                    .lock_unpoisoned()
                    .push((session.clone(), notice.text));
            }
        }
        sink.commit_message(report_message("Hello from the subagent."))
            .await?;
        Ok(QueryStop::Completed)
    }
}

/// 父运行：在登记过的运行里调用一个工具，记下结果。校验不过时结果同执行管线
/// （`<tool_use_error>…</tool_use_error>`，is_error）。
pub(crate) struct ParentRunner {
    pub(crate) registry: Arc<dyn ToolRegistry>,
    /// 工具调用看到的机器与本机服务。
    pub(crate) machine: MachineEnv,
    pub(crate) controller: ControllerServices,
    pub(crate) tool: String,
    pub(crate) input: Value,
    pub(crate) output: Arc<Mutex<Option<ToolOutput>>>,
    /// The progress the call sent (its `data`), in order.
    pub(crate) progress: Arc<Mutex<Vec<Value>>>,
    /// The call's tool use id (the shared test context's when None).
    pub(crate) tool_use: Option<rust_cli_kernel_api::ids::ToolUseId>,
}

pub(crate) fn workspace() -> WorkspaceRef {
    WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new("/Users/dev/work"),
    }
}

pub(crate) fn tool_context(session: &SessionId, run: &RunId) -> ToolUseContext {
    let env = Arc::new(UnusedEnvironment);
    ToolUseContext {
        session: session.clone(),
        run: run.clone(),
        workspace: workspace(),
        mode: PermissionMode::DontAsk,
        base_mode: PermissionMode::DontAsk,
        machine: machine(env.clone()),
        controller: controller_services(env),
        interactions: Arc::new(RecordingSink::default()),
        session_ops: Arc::new(RecordingSink::default()),
        operation: OperationContext::new(
            EnvironmentId::new("local"),
            Generation::new("g1"),
            OperationId::new("op_1"),
            Origin::Agent {
                session: session.clone(),
                run: run.clone(),
            },
        ),
        ..rust_cli_kernel_api::testing::tool_use_context()
    }
}

#[async_trait]
impl QueryRunner for ParentRunner {
    fn transcript(
        &self,
        _history: &[rust_cli_kernel_api::message::Message],
        _selection: &rust_cli_kernel_api::model::ModelSelection,
        _mid_system: Option<bool>,
    ) -> Vec<rust_cli_kernel_api::model::ApiMessage> {
        Vec::new()
    }

    async fn run(
        &self,
        request: QueryRequest,
        _sink: Arc<dyn RunSink>,
        _abort: Abort,
    ) -> Result<QueryStop, QueryError> {
        let tool = self.registry.find(&self.tool).unwrap();
        let (progress, mut updates) = mpsc::channel(64);
        let mut context = tool_context(&request.session, &request.run);
        context.agent = request.agent.clone();
        if let Some(tool_use) = &self.tool_use {
            context.tool_use = tool_use.clone();
        }
        context.machine = self.machine.clone();
        context.controller = self.controller.clone();
        let output = match tool.validate_input(&self.input, &context).await {
            Validation::Invalid { message, .. } => ToolOutput {
                content: vec![ToolResultContent::Text {
                    text: format!("<tool_use_error>{message}</tool_use_error>"),
                }],
                is_error: true,
                display: Value::Null,
            },
            // A stopped call settles as the executor settles it (`tools::Pipeline`): an error with its own message that
            // keeps its display.
            Validation::Ok => match tool.call(self.input.clone(), context, progress).await {
                Err(rust_cli_kernel_api::tool::ToolError::Stopped { message, display }) => {
                    ToolOutput {
                        content: vec![ToolResultContent::Text { text: message }],
                        is_error: true,
                        display,
                    }
                }
                // Any other failure: the bare message (the executor's `format_error` wraps it for the model).
                Err(error) => ToolOutput {
                    content: vec![ToolResultContent::Text {
                        text: error.to_string(),
                    }],
                    is_error: true,
                    display: Value::Null,
                },
                Ok(output) => output,
            },
        };
        *self.output.lock_unpoisoned() = Some(output);
        while let Ok(update) = updates.try_recv() {
            self.progress.lock_unpoisoned().push(update.data);
        }
        Ok(QueryStop::Completed)
    }
}

/// Fork: `StoreQueries::subagent_child_ids` of the memory store, held while the gate is shut; counts the reads that
/// started (an adoption in flight).
pub(crate) struct GatedChildren {
    store: Arc<MemoryStore>,
    open: tokio::sync::watch::Sender<bool>,
    reads: std::sync::atomic::AtomicUsize,
}

impl GatedChildren {
    fn new(store: Arc<MemoryStore>) -> Self {
        Self {
            store,
            open: tokio::sync::watch::channel(true).0,
            reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub(crate) fn hold(&self) {
        self.open.send_replace(false);
    }

    pub(crate) fn release(&self) {
        self.open.send_replace(true);
    }

    pub(crate) fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl rust_cli_kernel_api::store::StoreQueries for GatedChildren {
    async fn subagent_child_ids(
        &self,
        root: &SessionId,
    ) -> Result<Vec<SessionId>, rust_cli_kernel_api::store::StoreError> {
        // Reads first, then waits: the adoption holds what the store said before anything the test does meanwhile.
        let read =
            rust_cli_kernel_api::store::StoreQueries::subagent_child_ids(self.store.as_ref(), root)
                .await;
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|open| *open).await;
        read
    }

    async fn metering(
        &self,
        session: &SessionId,
    ) -> Result<
        rust_cli_kernel_api::metering::SessionMetering,
        rust_cli_kernel_api::store::StoreError,
    > {
        rust_cli_kernel_api::store::StoreQueries::metering(self.store.as_ref(), session).await
    }

    async fn request_stats(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::RequestStats, rust_cli_kernel_api::store::StoreError>
    {
        rust_cli_kernel_api::store::StoreQueries::request_stats(self.store.as_ref(), session).await
    }

    async fn activity(
        &self,
        query: rust_cli_kernel_api::metering::ActivityQuery,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, rust_cli_kernel_api::store::StoreError>
    {
        rust_cli_kernel_api::store::StoreQueries::activity(self.store.as_ref(), query).await
    }

    async fn put_record(
        &self,
        session: &SessionId,
        record: &rust_cli_kernel_api::store::FrontendRecord,
    ) -> Result<(), rust_cli_kernel_api::store::StoreError> {
        rust_cli_kernel_api::store::StoreQueries::put_record(self.store.as_ref(), session, record)
            .await
    }

    async fn records(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<
        Vec<rust_cli_kernel_api::store::FrontendRecord>,
        rust_cli_kernel_api::store::StoreError,
    > {
        rust_cli_kernel_api::store::StoreQueries::records(self.store.as_ref(), session, kind).await
    }
}

pub(crate) struct Harness {
    pub(crate) agents: Agents,
    pub(crate) store: Arc<MemoryStore>,
    /// Fork: the store's `subagent_child_ids` behind a gate (adoption reads it).
    pub(crate) children: Arc<GatedChildren>,
    pub(crate) tasks: Arc<MemoryTaskLists>,
    pub(crate) seen: Arc<Mutex<Vec<Seen>>>,
    pub(crate) absorbed: Arc<Mutex<Vec<(SessionId, String)>>>,
    /// 假的子循环没有工具边界（[`FakeQueries::no_boundary`]）。
    pub(crate) no_boundary: Arc<std::sync::atomic::AtomicBool>,
    /// 父运行里工具调用看到的机器与本机服务（缺省什么都不支持）。
    pub(crate) machine: MachineEnv,
    pub(crate) controller: ControllerServices,
    /// 只读快照问过的压缩器（F112）：每次问的模型与档位。
    pub(crate) compactor: Arc<ContextFake>,
    /// Fork: the top-level sessions a call opened (the kernel's open hook runs once per open, as `create_session_as`).
    pub(crate) opened: Arc<Mutex<std::collections::HashSet<SessionId>>>,
    /// Fork: the agent catalog (a test installs a Host snapshot source on it).
    pub(crate) catalog: Arc<crate::AgentCatalog>,
    /// Fork: `ContextRequest::inject_agents_md` of every context build, in order.
    pub(crate) injected: Arc<Mutex<Vec<bool>>>,
    /// Fork (rule 17): the skill-grant calls of the child runs.
    pub(crate) grants: Arc<RecordingGrants>,
    /// Fork (slice 3 layer B): the off-peak port every child start binds through; it answers what a test sets.
    pub(crate) off_peak: Arc<FakeOffPeak>,
    /// Fork (default Flash rule): the selection the parent runs of a call carry; the fixture selection by default.
    pub(crate) parent_selection: Arc<Mutex<rust_cli_kernel_api::model::ModelSelection>>,
    pub(crate) _scope: TaskScope,
}

/// The off-peak run of the top-level session `sess_parent` as a test sets it: what `OffPeakPort::child_binding` answers
/// (None: no run). Like the real port it answers only for the root session the run belongs to, so a caller that passes
/// a child session instead of its root sees no run.
pub(crate) struct FakeOffPeak {
    pub(crate) binding: Mutex<Option<rust_cli_kernel_api::off_peak::ChildBinding>>,
    root: SessionId,
}

impl Default for FakeOffPeak {
    fn default() -> Self {
        Self {
            binding: Mutex::new(None),
            root: SessionId::new("sess_parent"),
        }
    }
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::off_peak::OffPeakPort for FakeOffPeak {
    fn child_binding(
        &self,
        session: &SessionId,
    ) -> Option<rust_cli_kernel_api::off_peak::ChildBinding> {
        if session != &self.root {
            return None;
        }
        self.binding.lock_unpoisoned().clone()
    }

    fn overrides_child_selection(&self, session: &SessionId) -> bool {
        session == &self.root
            && self
                .binding
                .lock_unpoisoned()
                .as_ref()
                .is_some_and(|binding| binding.selection.is_some())
    }

    async fn request(
        &self,
        _session: &SessionId,
        _method: &str,
        _params: Value,
    ) -> Result<Value, rust_cli_kernel_api::off_peak::OffPeakError> {
        unreachable!("no host request in these tests")
    }
}

/// Fork: the harness's context (no attachments, no system) that records each build's `inject_agents_md`.
struct RecordingContext(Arc<Mutex<Vec<bool>>>);

#[async_trait]
impl rust_cli_kernel_api::orchestration::ContextBuilder for RecordingContext {
    async fn build(
        &self,
        request: ContextRequest,
        history: &[Message],
    ) -> Result<
        rust_cli_kernel_api::orchestration::BuiltContext,
        rust_cli_kernel_api::orchestration::OrchestrationError,
    > {
        self.0.lock_unpoisoned().push(request.inject_agents_md);
        FixedContext(Vec::new()).build(request, history).await
    }
}

/// 只读快照用的压缩器替身（修复线 F112，tui-panels.md §1.7）：上下文用量是“历史条数 × 1000 / 10000”，提示是
/// `Used{历史条数}`；记下每次问的（模型，档位），好核对用的是子代理的选择。
#[derive(Default)]
pub(crate) struct ContextFake {
    pub(crate) asked: Mutex<Vec<(String, Option<String>)>>,
}

impl ContextFake {
    fn ask(&self, selection: &rust_cli_kernel_api::model::ModelSelection) {
        self.asked
            .lock_unpoisoned()
            .push((selection.model.clone(), selection.reasoning.clone()));
    }
}

#[async_trait]
impl rust_cli_kernel_api::compaction::Compactor for ContextFake {
    fn should_auto_compact(
        &self,
        _history: &[Message],
        _selection: &rust_cli_kernel_api::model::ModelSelection,
    ) -> bool {
        false
    }

    fn context_usage(
        &self,
        history: &[Message],
        selection: &rust_cli_kernel_api::model::ModelSelection,
    ) -> Option<rust_cli_kernel_api::compaction::ContextOccupancy> {
        self.ask(selection);
        Some(rust_cli_kernel_api::compaction::ContextOccupancy {
            used_tokens: history.len() as u64 * 1_000,
            max_tokens: 10_000,
            compact_at: None,
            window_tokens: None,
        })
    }

    fn context_notice(
        &self,
        history: &[Message],
        _selection: &rust_cli_kernel_api::model::ModelSelection,
    ) -> Option<rust_cli_kernel_api::compaction::ContextNotice> {
        Some(rust_cli_kernel_api::compaction::ContextNotice::Used {
            percent: history.len() as u64,
        })
    }

    async fn compact(
        &self,
        _request: rust_cli_kernel_api::compaction::CompactRequest,
        _cancel: CancellationToken,
    ) -> Result<
        rust_cli_kernel_api::compaction::CompactResult,
        rust_cli_kernel_api::orchestration::OrchestrationError,
    > {
        Err(
            rust_cli_kernel_api::orchestration::OrchestrationError::Unsupported {
                what: "compact".to_owned(),
            },
        )
    }
}

pub(crate) fn harness(gate: Option<Arc<Notify>>) -> Harness {
    built(
        gate.map(Gate::Shared),
        true,
        machine(Arc::new(UnusedEnvironment)),
        no_peers(),
    )
}

/// Fork (node_desktop): the harness with the desktop agent's own tools (TaskOutput registered).
pub(crate) fn desktop_harness() -> Harness {
    desktop_harness_gated(None)
}

/// [`desktop_harness`] whose child runs wait on `gate`.
pub(crate) fn desktop_harness_gated(gate: Option<Arc<Notify>>) -> Harness {
    built_full(
        gate.map(Gate::Shared),
        true,
        machine(Arc::new(UnusedEnvironment)),
        no_peers(),
        &[],
        Arc::new(FixedClock(1_000)),
        None,
        true,
    )
}

/// [`desktop_harness_gated`] with the clock `clock` (the stall reminder's timer and the agents' start times follow it).
pub(crate) fn desktop_harness_clocked(
    gate: Arc<Notify>,
    clock: Arc<dyn rust_cli_kernel_api::clock::Clock>,
) -> Harness {
    built_full(
        Some(Gate::Shared(gate)),
        true,
        machine(Arc::new(UnusedEnvironment)),
        no_peers(),
        &[],
        clock,
        None,
        true,
    )
}

fn no_peers() -> Arc<dyn rust_cli_kernel_api::peers::PeerMessaging> {
    Arc::new(rust_cli_kernel_api::peers::NoPeers)
}

/// 同伴会话换成 `peers`（cross-session.md §1.3、§1.4）。
pub(crate) fn with_peers(peers: Arc<dyn rust_cli_kernel_api::peers::PeerMessaging>) -> Harness {
    built(None, true, machine(Arc::new(UnusedEnvironment)), peers)
}

/// 每个子会话分别放行；`keep_alive` 是交互模式（停放）还是 `-p`。
pub(crate) fn held(gates: &Gates, keep_alive: bool) -> Harness {
    held_with_env(gates, keep_alive, unsupported_machine())
}

/// 同 [`held`]，agents 自己用的机器换成 `machine`（子会话里后台命令的通知，agents.md §5.2）。
pub(crate) fn held_with_env(gates: &Gates, keep_alive: bool, machine: MachineEnv) -> Harness {
    built(
        Some(Gate::PerSession(gates.clone())),
        keep_alive,
        machine,
        no_peers(),
    )
}

/// 基础注册表按规则藏起 `hidden` 里的名字（整个工具的 deny 规则，tools-files.md §1.1.1）。
pub(crate) fn hiding(hidden: &'static [&'static str]) -> Harness {
    built_with(
        None,
        true,
        machine(Arc::new(UnusedEnvironment)),
        no_peers(),
        hidden,
        Arc::new(FixedClock(1_000)),
    )
}

/// 藏起一些名字的基础注册表：自己的工具里去掉它们，`hides` 告诉外层。
struct Hiding {
    inner: ListTools,
    hidden: &'static [&'static str],
}

impl rust_cli_kernel_api::testing::RegistryOverride for Hiding {
    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools = ToolRegistry::tools(&self.inner);
        tools.retain(|tool| !self.hidden.contains(&tool.name()));
        tools
    }

    fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        ToolRegistry::find(&self.inner, name).filter(|_| !self.hidden.contains(&name))
    }

    fn hides(&self, name: &str) -> bool {
        self.hidden.contains(&name)
    }
}

fn built(
    gate: Option<Gate>,
    keep_alive: bool,
    machine: MachineEnv,
    peers: Arc<dyn rust_cli_kernel_api::peers::PeerMessaging>,
) -> Harness {
    built_with(
        gate,
        keep_alive,
        machine,
        peers,
        &[],
        Arc::new(FixedClock(1_000)),
    )
}

/// 同 [`held_with_env`]，另给时钟（子代理里 monitor 的批与到期按时钟算，agents.md §5.3）。
pub(crate) fn held_with_clock(
    gates: &Gates,
    keep_alive: bool,
    machine: MachineEnv,
    clock: Arc<dyn rust_cli_kernel_api::clock::Clock>,
) -> Harness {
    built_with(
        Some(Gate::PerSession(gates.clone())),
        keep_alive,
        machine,
        no_peers(),
        &[],
        clock,
    )
}

/// 同 [`harness`]，另给执行环境的注册表（R3：远端机器上的 TaskStop、子代理的缺省机器）。
pub(crate) fn with_machines(
    machines: Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>,
) -> Harness {
    let local = machines.primary_machine();
    built_full(
        None,
        false,
        local,
        no_peers(),
        &[],
        Arc::new(FixedClock(1_000)),
        Some(machines),
        false,
    )
}

fn built_with(
    gate: Option<Gate>,
    keep_alive: bool,
    machine_env: MachineEnv,
    peers: Arc<dyn rust_cli_kernel_api::peers::PeerMessaging>,
    hidden: &'static [&'static str],
    clock: Arc<dyn rust_cli_kernel_api::clock::Clock>,
) -> Harness {
    built_full(
        gate,
        keep_alive,
        machine_env,
        peers,
        hidden,
        clock,
        None,
        false,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "测试组装的参数本来就是平铺的开关"
)]
fn built_full(
    gate: Option<Gate>,
    keep_alive: bool,
    machine_env: MachineEnv,
    peers: Arc<dyn rust_cli_kernel_api::peers::PeerMessaging>,
    hidden: &'static [&'static str],
    clock: Arc<dyn rust_cli_kernel_api::clock::Clock>,
    machines: Option<Arc<dyn rust_cli_kernel_api::env_registry::EnvironmentRegistry>>,
    node_desktop: bool,
) -> Harness {
    let scope = TaskScope::root("agents-test", |_| {});
    let store = Arc::new(MemoryStore::default());
    let children = Arc::new(GatedChildren::new(store.clone()));
    let tasks = Arc::new(MemoryTaskLists::default());
    let queries = FakeQueries {
        gate,
        ..FakeQueries::default()
    };
    let seen = queries.seen.clone();
    let absorbed = queries.absorbed.clone();
    let no_boundary = queries.no_boundary.clone();
    let base: Vec<Arc<dyn Tool>> = ["Bash", "Read", "Edit", "Workflow"]
        .into_iter()
        .map(|name| Arc::new(FakeTool::new(name, true, "")) as Arc<dyn Tool>)
        .collect();
    let compactor = Arc::new(ContextFake::default());
    let injected: Arc<Mutex<Vec<bool>>> = Arc::default();
    let catalog = Arc::new(crate::AgentCatalog::new(
        Arc::new(UnusedEnvironment),
        Arc::new(UnusedEnvironment),
    ));
    // 操作上下文与别的 ID 同一个来源（ID 的顺序不变，工作线 F134）。
    let ids: Arc<dyn rust_cli_kernel_api::clock::Ids> = Arc::new(SequentialIds::default());
    let grants = Arc::new(RecordingGrants::default());
    let off_peak = Arc::new(FakeOffPeak::default());
    let ports = AgentsPorts {
        store: store.clone(),
        ids: ids.clone(),
        clock,
        compactor: compactor.clone(),
        machines: machines.unwrap_or_else(|| {
            Arc::new(rust_cli_kernel_api::env_registry::PrimaryRegistry::new(
                machine_env.clone(),
                rust_cli_kernel_api::testing::controller_services(Arc::new(UnusedEnvironment)),
            ))
        }),
        catalog: catalog.clone(),
        tasks: tasks.clone() as Arc<dyn TaskListStore>,
        store_queries: children.clone(),
        queries: Arc::new(queries),
        context: Arc::new(RecordingContext(injected.clone())),
        spawner: scope.spawner(),
        peers,
        operations: rust_cli_kernel_api::env::Operations::new(
            rust_cli_kernel_api::ids::Generation::new(GENERATION),
            ids,
        ),
        incognito: Default::default(),
        sessions: Default::default(),
        skill_grants: grants.clone(),
        off_peak: Some(off_peak.clone()),
        project_memory: None,
        memory_files: None,
    };
    let agents = Agents::new(
        ports,
        Arc::new(Hiding {
            inner: ListTools(base),
            hidden,
        }),
        AgentsConfig {
            agent_memory_root: None,
            task_tools: crate::TaskTools::On,
            keep_alive,
            // 交互模式（停放）时后台子代理也能询问（agents.md §4.1.1）；测试的交互替身不给会话级入口。
            background_prompts: keep_alive,
            // fork 子代理由 TUI 的集成测试与 fork_tests.rs 覆盖（agents.md §8.1）。
            fork: false,
            // Fork (node_desktop): only the desktop harness registers TaskOutput.
            node_desktop,
            // 无进展提醒：测试用的时钟与驱动分开测（stall_tests.rs），这里取缺省。
            stall: crate::StallConfig::default(),
        },
    );
    Harness {
        agents,
        store,
        children,
        tasks,
        seen,
        absorbed,
        no_boundary,
        machine: machine(Arc::new(UnusedEnvironment)),
        controller: controller_services(Arc::new(UnusedEnvironment)),
        compactor,
        opened: Arc::default(),
        catalog,
        injected,
        grants,
        off_peak,
        parent_selection: Arc::new(Mutex::new(selection())),
        _scope: scope,
    }
}

impl Harness {
    /// 父运行里工具调用看到的机器换成 `machine`（controller 的服务不变，都返回 `Unsupported`）。
    pub(crate) fn set_machine(&mut self, machine: MachineEnv) {
        self.machine = machine;
    }

    /// 在会话 `session` 的一次运行里调用 `tool`。
    pub(crate) async fn call(&self, session: &str, tool: &str, input: Value) -> ToolOutput {
        self.call_with_progress(session, tool, input).await.0
    }

    /// [`Self::call`], with the progress the call sent.
    pub(crate) async fn call_with_progress(
        &self,
        session: &str,
        tool: &str,
        input: Value,
    ) -> (ToolOutput, Vec<Value>) {
        self.call_as(session, tool, input, None).await
    }

    /// [`Self::call_with_progress`] with the call's own tool use id.
    pub(crate) async fn call_as(
        &self,
        session: &str,
        tool: &str,
        input: Value,
        tool_use: Option<&str>,
    ) -> (ToolOutput, Vec<Value>) {
        self.call_as_in(
            session,
            tool,
            input,
            tool_use,
            &format!("run_parent_{tool}"),
            None,
        )
        .await
    }

    /// [`Self::call_as`] for a request of run `run`, which belongs to the off-peak execution `off_peak` when given
    /// (Fork, slice 3 layer B): a subagent that call starts inherits it.
    pub(crate) async fn call_as_in(
        &self,
        session: &str,
        tool: &str,
        input: Value,
        tool_use: Option<&str>,
        run: &str,
        off_peak: Option<&str>,
    ) -> (ToolOutput, Vec<Value>) {
        let output = Arc::new(Mutex::new(None));
        let progress = Arc::new(Mutex::new(Vec::new()));
        let parent = ParentRunner {
            registry: self.agents.registry(),
            machine: self.machine.clone(),
            controller: self.controller.clone(),
            tool: tool.to_owned(),
            input,
            output: output.clone(),
            progress: progress.clone(),
            tool_use: tool_use.map(rust_cli_kernel_api::ids::ToolUseId::new),
        };
        let runner = self.agents.track(Arc::new(parent));
        let session = SessionId::new(session);
        let meta = rust_cli_kernel_api::store::SessionMeta {
            id: session.clone(),
            kind: rust_cli_kernel_api::store::SessionKind::Interactive,
            parent: None,
            workspace: workspace(),
            title: String::new(),
            trace: rust_cli_kernel_api::ids::TraceId::new(session.as_str()),
            created_at_ms: 0,
            incognito: None,
        };
        self.store.create(meta.clone()).await.unwrap();
        // Fork: a top-level session the kernel runs a turn in was opened or created first (its open hook).
        if !session.as_str().starts_with("sess_subagent_")
            && self.opened.lock_unpoisoned().insert(session.clone())
        {
            self.agents.signals().session_opened(&meta);
        }
        // 子会话里的调用带子代理 ID（与主循环相同）：`sess_subagent_<id>` 里的 `<id>`。
        let agent = session
            .as_str()
            .strip_prefix("sess_subagent_")
            .map(rust_cli_kernel_api::ids::AgentId::new);
        let request = QueryRequest {
            agent,
            off_peak_execution: off_peak.map(str::to_owned),
            admission_run: None,
            ..QueryRequest::new(
                session,
                RunId::new(run),
                workspace(),
                Vec::new(),
                self.parent_selection.lock_unpoisoned().clone(),
                PermissionMode::DontAsk,
                QuerySource::MainThread,
            )
        };
        runner
            .run(request, Arc::new(RecordingSink::default()), Abort::new())
            .await
            .unwrap();
        let sent = std::mem::take(&mut *progress.lock_unpoisoned());
        (output.lock_unpoisoned().take().unwrap(), sent)
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock_unpoisoned().clone()
    }

    /// 后台子代理在自己的任务里跑：让出执行权，直到子循环至少开始了 `count` 次。
    pub(crate) async fn started(&self, count: usize) -> Vec<Seen> {
        for _ in 0..10_000 {
            let seen = self.seen();
            if seen.len() >= count {
                return seen;
            }
            tokio::task::yield_now().await;
        }
        panic!("the subagent loop did not start {count} times");
    }
}

pub(crate) fn text(output: &ToolOutput) -> String {
    match output.content.as_slice() {
        [rust_cli_kernel_api::message::ToolResultContent::Text { text }] => text.clone(),
        other => panic!("unexpected content {other:?}"),
    }
}

/// 单测里不关心时刻的 [`crate::live::Live`]：时钟固定在 0（以前是 live.rs 里只给测试用的 `ZeroClock`）。
impl Default for crate::live::Live {
    fn default() -> Self {
        Self::new(Arc::new(FixedClock(0)))
    }
}

/// Fork (rule 17): a test double with no skill catalog. Every entry is unresolved and no grant is kept; it records the
/// enrol and forget calls of the child runs and answers the Computer Use refusal with `refusal`.
#[derive(Default)]
pub(crate) struct RecordingGrants {
    /// `("enroll" | "forget", child)` in call order.
    pub(crate) calls: Mutex<Vec<(&'static str, SessionId)>>,
    pub(crate) refusal: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl rust_cli_kernel_api::subagent_config::SubagentSkillGrants for RecordingGrants {
    async fn grant(
        &self,
        _child: &SessionId,
        _workspace: &WorkspaceRef,
        entries: &[String],
    ) -> Vec<String> {
        entries.to_vec()
    }

    fn forget(&self, child: &SessionId) {
        self.calls.lock_unpoisoned().push(("forget", child.clone()));
    }

    fn enroll(&self, child: &SessionId) {
        self.calls.lock_unpoisoned().push(("enroll", child.clone()));
    }

    async fn computer_use_refusal(
        &self,
        _workspace: &WorkspaceRef,
        _entries: &[String],
    ) -> Option<String> {
        self.refusal.lock_unpoisoned().clone()
    }
}
