//! 跑一个子代理：建子会话、组装子循环、等它结束、整理结果（docs/specs/rust-cli/agents.md §4、§5）。

use std::sync::Arc;

use rust_cli_kernel_api::abort::{Abort, AbortReason};
use rust_cli_kernel_api::env_shell;
use rust_cli_kernel_api::ids::{AgentId, SessionId, TraceId};
use rust_cli_kernel_api::message::{ContentBlock, Message, UserMessage, UserOrigin};
use rust_cli_kernel_api::metering::CallStatus;
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::{QueryError, QueryRequest, QueryStop, ToolRegistry};
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::run_ledger::RunLedger;
use rust_cli_kernel_api::store::entry_kinds;
use rust_cli_kernel_api::store::{Fact, SessionKind, SessionMeta, StoreError};
use tokio_util::sync::CancellationToken;

use crate::Core;
use crate::child::{ChildSink, Parent, tool_use_blocks};
use crate::context::SubagentContext;
use crate::live::{AgentState, LiveAgent};
use crate::report::{self, Ending, Report};
use crate::routing;
use crate::runs::{RunInfo, Tracked};
use crate::toolset::{FilteredTools, ToolRule};

/// 子代理的模型：定义里的模型 ID（`inherit` 与缺省继承父运行），`effort` 参数优先于定义。provider 与账号连接
/// （Team Plan 的团队项目，工作线 F49）都跟父运行：同一个团队项目、换一个模型。
///
/// Fork: a full selection (a Host profile or a Settings override, specs/fork-rust-subagent-runtime-config.md rule 9)
/// wins over `model`: its provider, model and reasoning level; the connection follows the parent only on the same
/// provider, otherwise the platform picks it as for an App selection.
pub(crate) fn selection(
    parent: &ModelSelection,
    full: Option<&ModelSelection>,
    model: Option<&str>,
    effort: Option<String>,
) -> ModelSelection {
    let mut selection = match (full, model.filter(|model| *model != "inherit")) {
        (Some(full), _) => ModelSelection {
            provider: full.provider.clone(),
            model: full.model.clone(),
            reasoning: full.reasoning.clone(),
            connection: (full.provider == parent.provider)
                .then(|| parent.connection.clone())
                .flatten(),
        },
        (None, Some(model)) => ModelSelection {
            connection: parent.connection.clone(),
            ..ModelSelection::new(parent.provider.clone(), model.to_owned())
        },
        (None, None) => parent.clone(),
    };
    if effort.is_some() {
        selection.reasoning = effort;
    }
    selection
}

/// 子代理的模式：定义里的 `permissionMode` 覆盖父运行；bypassPermissions 只在父也是 bypass 时生效
/// （授权检查）。
pub(crate) fn mode(parent: PermissionMode, declared: Option<PermissionMode>) -> PermissionMode {
    match declared {
        Some(PermissionMode::BypassPermissions) if parent != PermissionMode::BypassPermissions => {
            parent
        }
        Some(mode) => mode,
        None => parent,
    }
}

fn user(core: &Core, text: &str, origin: UserOrigin, epilogue_start: Option<usize>) -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start,
        intent: None,
        id: core.ports.ids.message(),
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        origin,
    })
}

/// 提交到子会话（运行开头的输入）：同 `ChildSink::commit`，提交核心是这次运行的那一份 `RunLedger`（node-store.md §4，
/// 修复线 F6），之后交给 `ChildSink`。
async fn commit(
    core: &Core,
    session: &SessionId,
    ledger: &mut RunLedger,
    facts: Vec<Fact>,
) -> Result<(), StoreError> {
    let batch = ledger.batch(None, facts, core.ports.ids.as_ref());
    let turn = batch.turn.clone();
    core.ports.store.commit(session, batch).await?;
    ledger.committed(turn);
    Ok(())
}

/// 一次运行的开头：历史（最后一条是这次运行的输入）与这次运行的提交核心（带着子会话的当前轮）。
pub(crate) struct Opening {
    pub(crate) messages: Vec<Message>,
    pub(crate) ledger: RunLedger,
}

/// 建子会话并提交模型、模式与第一条 user 消息；返回登记好的子代理（状态为运行中）。
pub(crate) async fn create(
    core: &Core,
    mut agent: LiveAgent,
    parent: &RunInfo,
    prompt: &str,
) -> Result<(LiveAgent, Opening), StoreError> {
    // Fork: the child inherits its parent's incognito profile; its row stores it, like Node's child rows.
    let incognito = core.ports.incognito.get(&parent.session);
    let meta = SessionMeta {
        id: agent.child.clone(),
        kind: SessionKind::Subagent,
        parent: Some(parent.session.clone()),
        workspace: agent.workspace.clone(),
        title: agent.description.clone(),
        trace: TraceId::new(agent.root.as_str()),
        created_at_ms: core.ports.clock.now_ms(),
        incognito,
    };
    core.ports.store.create(meta).await?;
    core.ports.incognito.record(&agent.child, incognito);
    // Fork: the child reads its parent's workspace MCP group (the slot is already loaded).
    core.ports
        .sessions
        .record(&agent.child, agent.workspace.clone());
    inherit_directory(core, &agent).await;
    let first = user(core, prompt, UserOrigin::Human, None);
    let mut facts = vec![
        Fact::ModelSelected {
            selection: agent.selection.clone(),
        },
        Fact::ModeChanged { mode: agent.mode },
    ];
    // fork：子会话记下父会话与切点（溯源用，node-store.md §4.8.1）；继承的前缀不落库。
    if let Some(prefix) = &agent.fork_prefix {
        facts.push(Fact::Entry {
            kind: entry_kinds::FORK_PARENT.to_owned(),
            id: agent.agent.as_str().to_owned(),
            data: serde_json::json!({
                "parentSession": parent.session.as_str(),
                "throughMessageId": prefix
                    .iter()
                    .rev()
                    .nth(2)
                    .map(|message| message.id().as_str().to_owned()),
                "toolUseId": agent.tool_use.as_ref().map(|id| id.as_str().to_owned()),
            }),
        });
    }
    facts.push(Fact::MessageAppended {
        message: first.clone(),
    });
    let mut ledger = RunLedger::new(None);
    commit(core, &agent.child, &mut ledger, facts).await?;
    agent.state = AgentState::Running {
        abort: Abort::new(),
        mailbox: Vec::new(),
    };
    core.live.insert(agent.clone());
    let messages = with_prefix(&agent, vec![first]);
    Ok((agent, Opening { messages, ledger }))
}

/// 子会话的当前目录取父会话此刻的当前目录（派生时复制父会话的 cwd，之后主线程的
/// `cd` 传不过去，tools-files.md §3.3）。缺陷修复（F19）：以前子会话没有自己的 shell cwd，文件工具、判决链与 Bash 都
/// 落回工作区根——父会话 `cd sub` 之后，子代理的 `x.txt` 是根下的 x.txt。执行环境不支持时照旧（工作区根）。
async fn inherit_directory(core: &Core, agent: &LiveAgent) {
    let machine = core.ports.machines.primary_machine();
    let shell = machine.shell().as_ref();
    let cwd = env_shell::current_dir(shell, &agent.workspace, &agent.parent).await;
    if let Err(error) = shell.set_shell_cwd(&agent.child, cwd).await {
        tracing::debug!(%error, "the subagent starts in the workspace root");
    }
}

/// 续跑已结束或停放的子代理：在子会话里追加 user 消息（SendMessage 是用户来源；通知是 meta，
/// 来源 `task-notification`，agents.md §5.1），返回完整历史。
pub(crate) async fn resume(
    core: &Core,
    agent: &LiveAgent,
    message: &str,
    origin: UserOrigin,
    epilogue_start: Option<usize>,
) -> Result<Opening, StoreError> {
    let loaded = core.ports.store.load(&agent.child).await?;
    // Fork: the run's model and mode are stored when they changed (a desktop resume from the current profile, rule
    // 13), so reopening the child shows what it ran with; Node's `persistRuntimeModelSelection` does the same.
    let mut facts = Vec::new();
    if loaded.model.as_ref() != Some(&agent.selection) {
        facts.push(Fact::ModelSelected {
            selection: agent.selection.clone(),
        });
    }
    if loaded.mode != Some(agent.mode) {
        facts.push(Fact::ModeChanged { mode: agent.mode });
    }
    let mut messages = with_prefix(agent, loaded.messages);
    let next = user(core, message, origin, epilogue_start);
    let mut ledger = RunLedger::new(loaded.turn);
    facts.push(Fact::MessageAppended {
        message: next.clone(),
    });
    commit(core, &agent.child, &mut ledger, facts).await?;
    messages.push(next);
    Ok(Opening { messages, ledger })
}

/// fork 的子会话只存自己的消息：前面拼上内存里继承的前缀（修复线 L-A，agents.md §8.1.3）。
fn with_prefix(agent: &LiveAgent, own: Vec<Message>) -> Vec<Message> {
    match &agent.fork_prefix {
        Some(prefix) => prefix.iter().cloned().chain(own).collect(),
        None => own,
    }
}

/// 一次子循环的结果。
pub(crate) struct Finished {
    pub(crate) ending: Ending,
    pub(crate) report: Report,
    /// What the run counted (see `RunStats`). The workflow's actor turns read it; other callers ignore it.
    pub(crate) stats: crate::child::RunStats,
    /// 子循环本身出错（不是模型的 API 错误）。
    pub(crate) error: Option<QueryError>,
}

impl Finished {
    /// The failure reason after `failed: ` in a background agent's notification. Fork (node_desktop): Node's
    /// background runner passes the provider's own message for a rate limit or an overload, without Rust's
    /// `rate limited: ` / `model overloaded: ` prefix (`runner.ts` `selectExecutionErrorMessage`,
    /// `completion-notification.ts` `failureReason`; specs/fork-rust-agent-parity.md). A foreground Agent call
    /// keeps the formatted error.
    pub(crate) fn failure(&self, node_desktop: bool) -> Option<String> {
        use rust_cli_kernel_api::model::ModelError;
        self.error.as_ref().map(|error| match error {
            QueryError::Model(
                ModelError::RateLimited { message, .. } | ModelError::Overloaded { message },
            ) if node_desktop => message.clone(),
            error => error.to_string(),
        })
    }
}

fn abort_of(agent: &LiveAgent) -> Abort {
    match &agent.state {
        AgentState::Running { abort, .. } => abort.clone(),
        AgentState::Parked { .. } | AgentState::Finished(_) => Abort::new(),
    }
}

/// 跑到结束。前台时 `cancel` 是父工具调用的取消信号，收到后中止子循环并等它收尾。
pub(crate) async fn drive(
    core: &Arc<Core>,
    agent: &LiveAgent,
    opening: Opening,
    parent: Option<Parent>,
    cancel: Option<CancellationToken>,
) -> Finished {
    let Opening { messages, ledger } = opening;
    let started = core.ports.clock.now_ms();
    // 修正（2026-11-05）：`tool_uses` 是子会话里的 tool_use 块数（agents.md §2），续跑时也算之前几次运行的。以前只数
    // 这一次运行的，命令保活续跑后的第二次通知少算了第一次运行的工具。之前的从这次运行开头的历史数
    // （唯一来源是子会话），fork 继承的前缀是父会话的，不算。
    let inherited = agent.fork_prefix.as_ref().map_or(0, |prefix| prefix.len());
    let earlier: usize = messages
        .iter()
        .skip(inherited)
        .filter_map(|message| match message {
            Message::Assistant(assistant) => Some(tool_use_blocks(&assistant.content)),
            _ => None,
        })
        .sum();
    tracing::info!(
        event = "subagent.start",
        session = %agent.parent,
        agent = %agent.agent,
        child = %agent.child,
        agent_type = %agent.definition.agent_type,
        background = agent.background,
        depth = agent.depth,
        "subagent started"
    );
    let abort = abort_of(agent);
    // 这次运行开头的 user 消息是列表的最后一条（新建时是 prompt，续跑时是追加的消息）。
    let prompt = messages
        .last()
        .map_or_else(|| core.ports.ids.message(), |message| message.id().clone());
    let sink = Arc::new(
        ChildSink::new(
            core.ports.store.clone(),
            core.ports.ids.clone(),
            core.live.clone(),
            agent.agent.clone(),
            agent.child.clone(),
            prompt,
            parent,
        )
        .with_ledger(ledger)
        .asking(&agent.definition.agent_type, agent.asks.clone())
        .with_origin(agent)
        .with_core(core.clone())
        .with_execution(agent.shown.execution)
        .with_mutating(agent.on_mutating.clone())
        .with_requests(agent.on_request.clone()),
    );
    // Fork (node_desktop): an open side tab on the child session streams this run; the guard ends it on every exit.
    let mut mirrored = crate::mirror::MirrorRun::start(core, &agent.child, &agent.selection);
    let result = match core.registry() {
        Some(registry) => {
            run_loop(core, agent, registry, messages, sink.clone(), abort, cancel).await
        }
        // 主线程的注册表已随内核释放（R1-13）：不带工具空跑没有意义，按失败结束。
        None => Err(QueryError::Unsupported {
            what: "running a subagent after the kernel was released".to_owned(),
        }),
    };
    // 子会话这一轮的 `turn_usage`（usage.md §2.4）：用量行是观测，写不进去只记日志。
    let status = match &result {
        Ok(QueryStop::Aborted) => CallStatus::Cancelled,
        Ok(QueryStop::ApiError { .. }) | Err(_) => CallStatus::Error,
        Ok(
            QueryStop::Completed
            | QueryStop::MaxTurns
            | QueryStop::HookStopped
            | QueryStop::StopHookPrevented
            | QueryStop::Blocked { .. },
        ) => CallStatus::Completed,
    };
    if let Err(error) = sink.commit(vec![Fact::TurnEnded { status }]).await {
        tracing::warn!(%error, "the subagent turn usage could not be stored");
    }
    mirrored.finish(crate::mirror::outcome(&result));
    let (last, run_tool_uses) = sink.outcome();
    let run_stats = sink.run_stats();
    let tool_uses = earlier + run_tool_uses;
    let mut text = report::final_text(last.as_ref());
    let (ending, error) = match result {
        Ok(QueryStop::Aborted) => (Ending::Killed, None),
        Ok(QueryStop::ApiError { message, .. } | QueryStop::Blocked { message }) => {
            // 子循环以一条 API 错误消息结束，它就是最后的文本。
            if text.is_empty() {
                text = message;
            }
            (Ending::Completed, None)
        }
        // 工具的 hook 要求停止、SubagentStop 阻止继续：子代理按正常结束，结果是已有的文本（query.md §3）。
        Ok(
            QueryStop::Completed
            | QueryStop::MaxTurns
            | QueryStop::HookStopped
            | QueryStop::StopHookPrevented,
        ) => (Ending::Completed, None),
        // 失败时 `<result>` 仍是已有的文本，错误进 `<summary>`（`failed: <error>`，agents.md §5）。
        Err(error) => (Ending::Failed, Some(error)),
    };
    let duration_ms = core.ports.clock.now_ms().saturating_sub(started);
    // `Option` 的字段在 None 时不写（logging.md §2）。
    let failure = error.as_ref().map(ToString::to_string);
    tracing::info!(
        event = "subagent.end",
        session = %agent.parent,
        agent = %agent.agent,
        child = %agent.child,
        background = agent.background,
        ending = ?ending,
        duration_ms,
        tool_uses,
        error = failure.as_deref(),
        "subagent finished"
    );
    let last_usage = last.as_ref().and_then(|last| last.usage);
    Finished {
        ending,
        report: Report {
            text,
            tokens: report::tokens(last_usage),
            tool_uses,
            duration_ms,
        },
        stats: run_stats,
        error,
    }
}

/// The tools a child gets beyond its definition's: RespondToCoordinator for every child, and the submit tool for a
/// workflow actor that has a port (`submit::tools_for`).
pub(crate) fn child_tools(
    core: &Arc<Core>,
    agent: &LiveAgent,
) -> Vec<Arc<dyn rust_cli_kernel_api::tool::Tool>> {
    let mut tools = vec![crate::respond::tool(core.clone())];
    tools.extend(crate::submit::tools_for(agent.actor_port.as_ref()));
    tools
}

/// 组装子循环并跑到结束。前台时 `cancel` 是父工具调用的取消信号，收到后中止子循环并等它收尾。
async fn run_loop(
    core: &Arc<Core>,
    agent: &LiveAgent,
    registry: Arc<dyn ToolRegistry>,
    messages: Vec<Message>,
    sink: Arc<ChildSink>,
    abort: Abort,
    cancel: Option<CancellationToken>,
) -> Result<QueryStop, QueryError> {
    // Fork (rule 18): a child with a `memory` scope gets its memory tools and the persistent-memory prompt, when the
    // runtime has a storage root for agent memory.
    let mut definition = agent.definition.as_ref().clone();
    // A session that excludes memory (incognito) gets none, as Node's `incognitoExcludes(…, "memory")` gate.
    // The Host's switch is read only for a child that asks for memory.
    let memory_root = if definition.memory.is_some() {
        crate::persistent_memory::child_root(
            core.ports.project_memory.as_ref(),
            core.ports.incognito.excludes(
                &agent.child,
                rust_cli_kernel_api::incognito::IncognitoKey::Memory,
            ),
            &agent.child,
            core.agent_memory_root.as_deref(),
        )
        .await
    } else {
        None
    };
    // Fork (project memory, slice 3): the child's own root is registered for the length of its run, so Write and Edit into it
    // get the allow rule and the stamp. It is never the parent's project root.
    let mut _memory_files = None;
    if let (Some(scope), Some(storage_root)) = (definition.memory, memory_root) {
        let workspace = std::path::Path::new(agent.workspace.root.as_str());
        _memory_files = crate::persistent_memory::register_root(
            core.ports.memory_files.as_ref(),
            &agent.child,
            crate::persistent_memory::root(scope, storage_root, workspace, &definition.agent_type),
        );
        let memory_prompt =
            crate::persistent_memory::load(scope, storage_root, workspace, &definition.agent_type)
                .await;
        crate::persistent_memory::project_memory_tools(&mut definition);
        definition.prompt = if definition.prompt.trim().is_empty() {
            memory_prompt
        } else {
            format!("{}\n\n{memory_prompt}", definition.prompt)
        };
    }
    // fork：主线程的整份注册表与主线程的 system（同对照实现，修复线 L-A，agents.md §8.1.2）。
    let (tools, context): (
        Arc<dyn ToolRegistry>,
        Arc<dyn rust_cli_kernel_api::orchestration::ContextBuilder>,
    ) = if agent.fork_prefix.is_some() {
        let registry: Arc<dyn ToolRegistry> = Arc::new(crate::toolset::ForkChildTools {
            inner: registry,
            node_child: core.node_desktop,
            child_tools: child_tools(core, agent),
        });
        (
            registry,
            Arc::new(crate::fork::ForkContext {
                inner: core.ports.context.clone(),
            }),
        )
    } else {
        (
            Arc::new(FilteredTools {
                inner: registry,
                rule: ToolRule::new(&definition, agent.background, agent.depth)
                    .with_questions(core.node_desktop)
                    .node_child(core.node_desktop),
                child_tools: child_tools(core, agent),
            }),
            Arc::new(SubagentContext {
                inner: core.ports.context.clone(),
                system: if definition.agent_type == crate::actor_turn::WORKFLOW_ACTOR_AGENT_TYPE {
                    report::workflow_actor_system(&definition.prompt)
                } else {
                    report::system(
                        &definition.prompt,
                        core.ports.incognito.get(&agent.child).as_ref(),
                        agent.execution_worktree.as_ref(),
                        core.node_desktop,
                    )
                },
                inject_agents_md: agent.definition.inject_agents_md,
            }),
        )
    };
    // Fork (rule 17): every child run is enrolled in the skill catalog (it hides the official Computer Use skills, as
    // Node's `FilteredSkillPort` does for any child), and the child's `skills` list grants its skills for this run. The
    // guard drops both when the run ends.
    core.ports.skill_grants.enroll(&agent.child);
    let _skill_enrolment = SkillGrantGuard {
        grants: core.ports.skill_grants.clone(),
        child: agent.child.clone(),
    };
    if let Some(entries) = agent.definition.skills.as_deref()
        && agent.fork_prefix.is_none()
    {
        let unresolved = core
            .ports
            .skill_grants
            .grant(&agent.child, &agent.workspace, entries)
            .await;
        if !unresolved.is_empty() {
            tracing::warn!(
                agent = %agent.definition.agent_type,
                unresolved = ?unresolved,
                "subagent skill entries matched no discovered skill"
            );
        }
    }
    let runner = Tracked {
        inner: core.ports.queries.runner(tools, context),
        book: core.runs.clone(),
    };
    // Fork (slice 3 layer B, Node `getOffPeakExecution(this)` then `runExploreAgent`): every start, a resume included,
    // binds the child to the session's current open run, in one answer: the run's model with its ticket, or the user's
    // model with none. With no open run the child runs on the model Node picks without one (`agent.selection`, chosen
    // from the session's selection and the definition) and counts for no run. A child therefore never sends an
    // off-peak model without the ticket that goes with it.
    // A workflow actor is not a subagent of the session's turn: it is never bound.
    let binding = core
        .ports
        .off_peak
        .as_ref()
        .filter(|_| agent.actor_port.is_none())
        .and_then(|port| port.child_binding(&agent.root));
    core.live.set_off_peak_execution(
        &agent.agent,
        binding.as_ref().map(|binding| binding.execution.clone()),
    );
    let (selection, off_peak_execution, off_peak_ticket) = match binding {
        Some(binding) => (
            binding.selection.unwrap_or_else(|| agent.selection.clone()),
            Some(binding.execution),
            binding.ticket,
        ),
        None => (agent.selection.clone(), None, None),
    };
    let request = QueryRequest {
        agent: Some(agent.agent.clone()),
        max_turns: agent.definition.max_turns,
        // 子代理的缺省机器（R3，remote-exec.md §20.6）：派生时 Agent 的 `machine`。
        default_machine: agent.machine.clone(),
        // Fork: the run carries the definition's `injectAgentsMd` into its compaction too (rule 15).
        inject_agents_md: agent.definition.inject_agents_md,
        // Fork (slice 3 layer B): a subagent inside an off-peak turn is sent on that run's ticket, nested ones too.
        off_peak_execution,
        off_peak_ticket,
        // W6b part 2b: a workflow actor's runs are admitted under its run. Nothing else sets it.
        admission_run: agent.admission_run.clone(),
        ..QueryRequest::new(
            agent.child.clone(),
            core.ports.ids.run(),
            agent.workspace.clone(),
            messages,
            selection,
            agent.mode,
            QuerySource::Subagent(agent.definition.agent_type.clone()),
        )
    };
    let run = rust_cli_kernel_api::orchestration::QueryRunner::run(
        &runner,
        request,
        sink.clone(),
        abort.clone(),
    );
    tokio::pin!(run);
    match cancel {
        Some(cancel) => tokio::select! {
            result = &mut run => result,
            () = cancel.cancelled() => {
                abort.abort(AbortReason::User);
                run.await
            }
        },
        None => run.await,
    }
}

/// 后台运行：在 agents 的作用域里跑；结束后按 agents.md §5.1 停放、续跑或送出通知（`routing`）。
pub(crate) fn background(core: &Arc<Core>, agent: LiveAgent, opening: Opening) {
    let task_core = core.clone();
    let _task = core.ports.spawner.spawn("subagent", async move {
        let finished = drive(&task_core, &agent, opening, None, None).await;
        let settled = routing::settle(&task_core, &agent.agent, &finished).await;
        routing::wake(&task_core, settled.wakes).await;
    });
}

/// 新子代理的 ID（Node 的 `agent_<uuid>` 与 `sess_subagent_agent_<uuid>`）。
pub(crate) fn ids(core: &Core) -> (AgentId, SessionId) {
    core.ports.ids.subagent()
}

#[cfg(test)]
#[path = "spawn_tests.rs"]
mod tests;

/// Fork (rule 17): drops a child's skill enrolment and grant when its run ends, on every exit path.
struct SkillGrantGuard {
    grants: Arc<dyn rust_cli_kernel_api::subagent_config::SubagentSkillGrants>,
    child: rust_cli_kernel_api::ids::SessionId,
}

impl Drop for SkillGrantGuard {
    fn drop(&mut self) {
        self.grants.forget(&self.child);
    }
}
