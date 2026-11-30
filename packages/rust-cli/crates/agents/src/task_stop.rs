//! TaskStop（docs/specs/rust-cli/agents.md §6）：停
//! 本会话的后台子代理，或经执行环境停后台命令。描述与 schema 在 `prompts/tools/TaskStop.json`。
//!
//! 后台命令的登记只在执行环境的账本里（shell-permissions.md §2.6），这里每次都去问，不另记任务表。

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_kernel_api::env::OperationContext;
use rust_cli_kernel_api::env_shell::{BackgroundStatus, BackgroundStop, BackgroundTask};
use rust_cli_kernel_api::ids::{
    AgentId, MachineName, OperationId, SessionId, ShellTaskId, WorkflowRunId,
};
use rust_cli_kernel_api::machine::MachineEnv;
use rust_cli_kernel_api::permission::PermissionDecision;
use rust_cli_kernel_api::tool::{
    PromptContext, Tool, ToolError, ToolOutput, ToolProgress, ToolUseContext, Validation, invalid,
};
use rust_cli_kernel_api::workflow_run::{
    CancelInitiator, DynamicWorkflowRunError, DynamicWorkflowRunPort,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::Core;
use crate::live::{AgentState, LiveAgent};
use crate::routing;
use rust_cli_kernel_api::tool_names;

const NAME: &str = tool_names::TASK_STOP;

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    shell_id: Option<String>,
}

/// 要停的对象。
enum Target {
    /// 子代理的 ID 与 description。
    Agent(AgentId, String),
    /// 执行环境里还在跑的后台命令，带它所在的会话（主线程可能停子代理的命令）与机器（R3）。
    Command(Found),
}

/// 结果（`JSON.stringify` 输出对象，键序固定）。
#[derive(Serialize)]
struct Stopped<'a> {
    message: String,
    task_id: &'a str,
    task_type: &'a str,
    command: &'a str,
    /// 远端机器上的命令所在的机器（F98，remote-exec.md §25.2.4）；本机不写。
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<&'a str>,
}

/// 显示用的命令最多这么多个字符。
const MAX_SHOWN_CHARS: usize = 160;

/// 显示用的命令：去掉控制字符、空白合成一个空格、首尾去空、超过 160 个字符时截断加 `…`。
fn shown(text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    let joined = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > MAX_SHOWN_CHARS {
        let head: String = joined.chars().take(MAX_SHOWN_CHARS).collect();
        format!("{head}\u{2026}")
    } else {
        joined
    }
}

fn task_id(input: &Value) -> Option<String> {
    let input: Input = serde_json::from_value(input.clone()).ok()?;
    input.task_id.or(input.shell_id).filter(|id| !id.is_empty())
}

pub(crate) struct TaskStopTool {
    pub(crate) core: Arc<Core>,
}

/// 发起停止的一方：TaskStop 工具（模型，可能在子代理里）或用户（`/tasks`，主线程）。两者走同一条路径
/// （docs/specs/rust-cli/tui-display.md §3.1）。
pub(crate) struct Caller<'a> {
    pub(crate) session: &'a SessionId,
    pub(crate) agent: Option<&'a AgentId>,
    pub(crate) machine: &'a MachineEnv,
    pub(crate) operation: &'a OperationContext,
    /// Fork: the user stops it from the desktop (the notification reads `was stopped by user`).
    pub(crate) by_user: bool,
    /// Fork (W8a, 9.48): the stop is the user's (the GUI cancel, `/tasks`), not the model's TaskStop. It names a run's
    /// initiator, which `by_user` does not (the desktop flag is set for every user stop of a desktop build).
    pub(crate) user: bool,
}

/// 后台命令所在的会话与机器（R3：TaskStop 按任务所在的机器停，remote-exec.md §20.7.2）。
struct Found {
    session: SessionId,
    machine: MachineEnv,
}

impl<'a> Caller<'a> {
    fn of(context: &'a ToolUseContext) -> Self {
        Self {
            session: &context.session,
            agent: context.agent.as_ref(),
            machine: &context.machine,
            operation: &context.operation,
            by_user: false,
            user: false,
        }
    }
}

/// Fork (W8a, 9.48): the command text a run's stop reports (Node's run has no command line of its own).
const RUN_COMMAND: &str = "workflow run";

/// Fork (W8a, 9.48): a run's journal detail, when the run belongs to the session asking. The port reads any journal row
/// (as Node's `getRunDetail` does), so the ownership flag decides. The unsupported fallback means "no run port here" and
/// is `Ok(None)`; any other failure is returned, since it is not the same as "not a run".
async fn owned_run_detail(
    port: &dyn DynamicWorkflowRunPort,
    run: &WorkflowRunId,
) -> Result<Option<Value>, DynamicWorkflowRunError> {
    match port.get_run_detail(run).await {
        Ok(Some(detail)) => {
            Ok((detail.get("ownedByThisSession") == Some(&Value::Bool(true))).then_some(detail))
        }
        Ok(None) => Ok(None),
        Err(error) if error.is_unsupported() => Ok(None),
        Err(error) => Err(error),
    }
}

/// 成功停止：（任务 ID、`local_agent` / `local_bash`、描述或命令、远端的机器）。
pub(crate) struct StoppedTask {
    pub(crate) id: String,
    pub(crate) task_type: &'static str,
    pub(crate) command: String,
    /// 命令所在的机器（F98）；子代理是主 env。
    pub(crate) machine: MachineName,
}

impl StoppedTask {
    /// 结果里的 `message`。
    pub(crate) fn message(&self) -> String {
        format!("Successfully stopped task: {} ({})", self.id, self.command)
    }
}

impl TaskStopTool {
    /// 能看到的子代理：主线程看同一个顶层会话里的全部，子代理只看自己启动的。
    fn visible(&self, agent: &LiveAgent, context: &Caller<'_>) -> bool {
        match context.agent {
            None => agent.root == *context.session,
            Some(_) => agent.parent == *context.session,
        }
    }

    /// `No task found with ID: <id>`，有在跑的后台子代理时列出它们。
    fn not_found(&self, id: &str, context: &Caller<'_>) -> String {
        let root = self.core.live.root_of(context.session);
        let running: Vec<String> = self
            .core
            .live
            .background_in(&root)
            .into_iter()
            .filter(|agent| Some(&agent.agent) != context.agent)
            .map(|agent| {
                format!(
                    "{} ({})",
                    agent.agent,
                    shown(&agent.description).replace('`', "'")
                )
            })
            .collect();
        let mut text = format!("No task found with ID: {}", shown(id));
        if !running.is_empty() {
            text.push_str(&format!(
                ". Running background agents: {}",
                running.join(", ")
            ));
        }
        text
    }

    /// 先找子代理，再问执行环境的后台命令；找不到或不在跑时是校验错误的文本。
    async fn find(&self, id: &str, context: &Caller<'_>) -> Result<Target, String> {
        let not_running = |status: &str| format!("Task {id} is not running (status: {status})");
        let agent = self
            .core
            .live
            .get(&AgentId::new(id))
            .filter(|agent| self.visible(agent, context));
        if let Some(agent) = agent {
            return match agent.state {
                AgentState::Finished(ending) => Err(not_running(ending.status().as_str())),
                // 停放的也能停（agents.md §5.1）。
                AgentState::Running { .. } | AgentState::Parked { .. } => {
                    Ok(Target::Agent(agent.agent, agent.description))
                }
            };
        }
        // 依次问本机与连上的远端机器（暂定，remote-exec.md §20.7.2）：任务 ID 由 operationId 派生，跨机器不重复。
        for machine in self.machines(context) {
            for session in self.command_sessions(context) {
                let key = BackgroundTask {
                    session: session.clone(),
                    task: ShellTaskId::new(id),
                    notify_stop: false,
                };
                match machine.background().background_command(key).await {
                    Ok(Some(info)) if info.status == BackgroundStatus::Running => {
                        return Ok(Target::Command(Found { session, machine }));
                    }
                    Ok(Some(info)) => return Err(not_running(info.status.as_str())),
                    // 执行环境不支持后台命令时同“不认识”。
                    Ok(None) | Err(_) => {}
                }
            }
        }
        Err(self.not_found(id, context))
    }

    /// 要问的机器：调用方的（本机），再是连上的远端机器（按名字）。
    fn machines(&self, context: &Caller<'_>) -> Vec<MachineEnv> {
        let registry = &self.core.ports.machines;
        let mut machines = vec![context.machine.clone()];
        machines.extend(
            registry
                .machines()
                .machines
                .iter()
                .filter_map(|remote| registry.machine(&MachineName::new(remote.name.as_str()))),
        );
        machines
    }

    /// 停止停放的子代理时，停掉它子会话里还在跑的后台命令（L18：
    /// `killing orphaned shell task`）。它派生的后台子代理不停（不级联停止子代理）。每次停止的 operationId
    /// 由这次 TaskStop 的 operationId 加任务 ID 派生，重放时相同（README §6 规则 3）；已结束、不认识的忽略。
    /// The background commands in a parked agent's child session, read while it is parked in `execution`: the cleanup
    /// targets of stopping it. None when it is no longer parked in that execution.
    async fn parked_commands(
        &self,
        agent: &AgentId,
        execution: u64,
        context: &Caller<'_>,
    ) -> Option<(LiveAgent, Vec<ShellTaskId>)> {
        let entry = self.core.live.get(agent)?;
        if entry.shown.execution != execution || !matches!(entry.state, AgentState::Parked { .. }) {
            return None;
        }
        let commands = context
            .machine
            .shell()
            .shell_state(&entry.workspace, &entry.child)
            .await
            .map(|state| state.background)
            .unwrap_or_default();
        Some((entry, commands))
    }

    /// Stops the commands read by [`Self::parked_commands`].
    async fn stop_commands(
        &self,
        entry: &LiveAgent,
        commands: Vec<ShellTaskId>,
        context: &Caller<'_>,
    ) {
        for task in commands {
            let mut operation = context.operation.clone();
            operation.operation = OperationId::new(format!("{}_{}", operation.operation, task));
            let key = BackgroundTask {
                session: entry.child.clone(),
                task,
                notify_stop: false,
            };
            if let Err(error) = context
                .machine
                .background()
                .stop_background_command(operation, key)
                .await
            {
                tracing::warn!(%error, "a parked agent's command was not stopped");
            }
        }
    }

    /// 按顺序去问哪些会话的后台命令：自己的；主线程再加这个顶层会话里各子代理的子会话。
    ///
    /// 修正（L18）：以前只问本会话，主线程停子代理启动的命令时回 `No task found`。任务表按进程看，
    /// 主线程能停任何任务，子代理只停自己的。账本仍只在执行环境里，
    /// 这里逐个子会话问，不另记任务表。
    fn command_sessions(&self, context: &Caller<'_>) -> Vec<SessionId> {
        let mut sessions = vec![context.session.clone()];
        if context.agent.is_none() {
            sessions.extend(self.core.live.with(|agents| {
                agents
                    .values()
                    .filter(|agent| agent.root == *context.session)
                    .map(|agent| agent.child.clone())
                    .collect::<Vec<_>>()
            }));
        }
        sessions
    }

    /// Fork: ends `agent` if it is still parked in `execution`, as [`Self::stop`] does for a parked agent; false when
    /// it no longer is (it woke, and may be parked again in a later execution).
    ///
    /// The cleanup targets are read before the transition, while it is parked in `execution`: once it has ended, a
    /// SendMessage may restart it in the same child session, and a later read would stop that new run's commands.
    /// The transition checks the same execution, so no run started between the read and the transition (Node captures
    /// the stopped execution's controller before it publishes the terminal state, core `runner.ts`).
    pub(crate) async fn stop_parked(
        &self,
        agent: &AgentId,
        execution: u64,
        context: &Caller<'_>,
    ) -> bool {
        let Some((entry, commands)) = self.parked_commands(agent, execution, context).await else {
            return false;
        };
        // Fork (node_desktop): ended as Node's killed run is (`was stopped by ZCode` for the model's stop, `by user` for
        // the user's), without the parked report or usage. The TUI keeps upstream's `KilledParked`.
        let ending = match (self.core.node_desktop, context.by_user) {
            (true, false) => crate::report::Ending::Killed,
            (true, true) => crate::report::Ending::KilledByUser,
            (false, _) => crate::report::Ending::KilledParked,
        };
        let Some(wakes) = routing::stop_parked(&self.core, agent, execution, ending) else {
            return false;
        };
        self.stop_commands(&entry, commands, context).await;
        routing::wake(&self.core, wakes).await;
        true
    }

    /// The run ports a stop reads, in order: the caller's own session, and for the main thread each subagent session of its
    /// tree. Node's subagent runtimes share the parent's task registry, so the main thread sees the runs a subagent started
    /// (divergence 610); the same scope as the commands (`command_sessions`, L18). A subagent sees only its own.
    fn run_ports(&self, context: &Caller<'_>) -> Vec<Arc<dyn DynamicWorkflowRunPort>> {
        let Some(sessions) = self.core.run_sessions.get() else {
            return Vec::new();
        };
        self.command_sessions(context)
            .iter()
            .map(|session| sessions.for_session(session))
            .collect()
    }

    /// Fork (W8a, 9.48): the journal detail of a workflow run this session or one of its subagents owns, under `id`. None
    /// when no run port is wired or none of the sessions has such a run, so the id is not a run.
    async fn session_run(
        &self,
        id: &str,
        context: &Caller<'_>,
    ) -> Result<Option<Value>, DynamicWorkflowRunError> {
        for port in self.run_ports(context) {
            if let Some(detail) = owned_run_detail(port.as_ref(), &WorkflowRunId::new(id)).await? {
                return Ok(Some(detail));
            }
        }
        Ok(None)
    }

    /// Fork (W8a, 9.48): stops a workflow run of this session (or of a subagent's, for the main thread) through the run
    /// port, as Node's `stopBackgroundTask` does for a `local_dynamic_workflow`: the user's stop is `user`, the model's
    /// TaskStop is `model`. A run that already ended is not running (strict, as Node's TaskStop). None when no session holds
    /// such a run, so the id goes on to the subagents and the commands.
    async fn stop_run(
        &self,
        id: &str,
        context: &Caller<'_>,
    ) -> Option<Result<StoppedTask, ToolError>> {
        let run = WorkflowRunId::new(id);
        let initiator = if context.user {
            CancelInitiator::User
        } else {
            CancelInitiator::Model
        };
        let failed = |error: DynamicWorkflowRunError| -> Option<Result<StoppedTask, ToolError>> {
            Some(Err(ToolError::Failed {
                message: error.to_string(),
            }))
        };
        for port in self.run_ports(context) {
            match port.cancel(&run, initiator.clone()).await {
                Ok(true) => {
                    return Some(Ok(StoppedTask {
                        id: id.to_owned(),
                        task_type: "local_dynamic_workflow",
                        command: RUN_COMMAND.to_owned(),
                        machine: MachineName::primary(),
                    }));
                }
                Ok(false) => match owned_run_detail(port.as_ref(), &run).await {
                    Ok(Some(detail)) => {
                        let status = detail
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .to_owned();
                        return Some(Err(ToolError::Failed {
                            message: format!("Task {id} is not running (status: {status})"),
                        }));
                    }
                    Ok(None) => {}
                    Err(error) => return failed(error),
                },
                Err(error) if error.is_unsupported() => {}
                Err(error) => return failed(error),
            }
        }
        None
    }

    /// 停止一个任务（TaskStop 的 `call` 与用户的 `/tasks` 共用）。校验之后状态可能变了（命令刚好自己结束）：
    /// 按执行时的结果报错（StopTaskError）。
    pub(crate) async fn stop(
        &self,
        id: &str,
        context: &Caller<'_>,
    ) -> Result<StoppedTask, ToolError> {
        // Fork (W8a, 9.48): a workflow run is stopped the same way for the user and the model (one path, the run port).
        if let Some(stopped) = self.stop_run(id, context).await {
            return stopped;
        }
        match self.find(id, context).await {
            Ok(Target::Agent(agent, description)) => {
                if let Some(execution) = self.core.live.stop(&agent, context.by_user) {
                    // Fork (node_desktop): Node's TaskStop returns after the agent has stopped, so its
                    // `was stopped by ZCode` notification joins the same model request as this tool result.
                    if self.core.node_desktop && !context.by_user {
                        self.core.live.left_running(&agent, execution).await;
                    }
                } else {
                    let execution = self
                        .core
                        .live
                        .get(&agent)
                        .map(|entry| entry.shown.execution);
                    let stopped = match execution {
                        Some(execution) => self.stop_parked(&agent, execution, context).await,
                        None => false,
                    };
                    // Fork: a stop that ended nothing (it woke or ended meanwhile) is refused, as Node rejects a
                    // TaskStop whose claim failed (`task-stop.ts`, `background_task_not_running`).
                    if !stopped {
                        let status = self
                            .core
                            .live
                            .get(&agent)
                            .map_or("unknown", |entry| entry.status().as_str());
                        return Err(ToolError::Failed {
                            message: format!("Task {id} is not running (status: {status})"),
                        });
                    }
                }
                Ok(StoppedTask {
                    id: id.to_owned(),
                    task_type: "local_agent",
                    command: description,
                    machine: MachineName::primary(),
                })
            }
            Ok(Target::Command(Found { session, machine })) => {
                // Fork (node_desktop): the stopped command still records its killed notice (Node).
                let notify = self.core.node_desktop;
                let key = BackgroundTask {
                    session: session.clone(),
                    task: ShellTaskId::new(id),
                    notify_stop: notify,
                };
                match machine
                    .background()
                    .stop_background_command(context.operation.clone(), key)
                    .await?
                {
                    BackgroundStop::Stopped { command } => {
                        // A stop sends no notice, so nothing else tells an off-peak run waiting on this command that its
                        // work changed: the change tick makes the Host read the run's work again.
                        self.core.live.with(|_| ());
                        // 停掉的命令不发通知：只为命令停放的子代理不会再被它唤醒，重新判断一次（agents.md §5.2 第 5 条）。
                        let owner = self.core.live.with(|agents| {
                            agents
                                .values()
                                .find(|agent| agent.child == session)
                                .map(|agent| agent.agent.clone())
                        });
                        if let Some(owner) = owner {
                            let wakes = routing::release(&self.core, &owner).await;
                            routing::wake(&self.core, wakes).await;
                        }
                        Ok(StoppedTask {
                            id: id.to_owned(),
                            task_type: "local_bash",
                            command,
                            machine: machine.name().clone(),
                        })
                    }
                    BackgroundStop::NotRunning { status } => Err(ToolError::Failed {
                        message: format!("Task {id} is not running (status: {})", status.as_str()),
                    }),
                    BackgroundStop::NotFound => Err(ToolError::Failed {
                        message: self.not_found(id, context),
                    }),
                }
            }
            Err(message) => Err(ToolError::Failed { message }),
        }
    }
}

/// 回执。缺陷修复（Docker 试用 L10，F98）：停远端机器上的命令时，回执与工具行都看不出停的是哪台上的；现在回执多
/// `machine`，display 带它给 TUI 的工具行（本机不变，参照版本的形状）。
fn json(stopped: &StoppedTask) -> ToolOutput {
    let message = stopped.message();
    let receipt = Stopped {
        message,
        task_id: &stopped.id,
        task_type: stopped.task_type,
        command: &stopped.command,
        machine: stopped.machine.remote(),
    };
    let text = serde_json::to_string(&receipt).unwrap_or_default();
    let mut output = rust_cli_kernel_api::tool::text(text);
    if let Some(machine) = stopped.machine.remote() {
        output.display = serde_json::json!({ "machine": machine });
    }
    output
}

#[async_trait]
impl Tool for TaskStopTool {
    fn name(&self) -> &str {
        NAME
    }

    /// TaskStop 的旧名。
    /// 延迟加载（docs/specs/rust-cli/tools-more.md §3.1）。
    fn should_defer(&self) -> bool {
        true
    }

    fn search_hint(&self) -> Option<&str> {
        Some("kill a running background task")
    }

    fn input_schema(&self) -> Value {
        rust_cli_prompts::definition(NAME).schema.clone()
    }

    fn description(&self, _context: &PromptContext) -> String {
        rust_cli_prompts::definition(NAME).description.clone()
    }

    fn is_read_only(&self, _input: &Value) -> bool {
        false
    }

    /// TaskStop 可以与别的调用并发。
    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn validate_input(&self, input: &Value, context: &ToolUseContext) -> Validation {
        let Some(id) = task_id(input) else {
            return invalid("Missing required parameter: task_id".to_owned());
        };
        // Fork (W8a, 9.48): the run check goes first, as in `stop`, so both classify an id the same way.
        match self.session_run(&id, &Caller::of(context)).await {
            Ok(Some(_)) => return Validation::Ok,
            Ok(None) => {}
            Err(error) => return invalid(error.to_string()),
        }
        match self.find(&id, &Caller::of(context)).await {
            Ok(_) => Validation::Ok,
            Err(message) => invalid(message),
        }
    }

    async fn check_permissions(
        &self,
        _input: &Value,
        _context: &ToolUseContext,
    ) -> PermissionDecision {
        PermissionDecision::Allow {
            updated_input: None,
        }
    }

    async fn call(
        &self,
        input: Value,
        context: ToolUseContext,
        _progress: mpsc::Sender<ToolProgress>,
    ) -> Result<ToolOutput, ToolError> {
        let Some(id) = task_id(&input) else {
            return Err(ToolError::Failed {
                message: "Missing required parameter: task_id".to_owned(),
            });
        };
        self.stop(&id, &Caller::of(&context))
            .await
            .map(|stopped| json(&stopped))
    }
}

#[cfg(test)]
#[path = "task_stop_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "task_stop_run_tests.rs"]
mod run_tests;
