//! 内核会话 API 的本地实现（[`Kernel`]）：建会话、打开会话（冷加载）、列出会话。

use super::*;
use rust_cli_kernel_api::env::EnvPath;
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::ExecutionState;

#[async_trait]
impl Kernel for LocalKernel {
    async fn create_session(&self, request: CreateSession) -> Result<SessionId, KernelError> {
        self.create_session_as(request, StartSource::Startup).await
    }

    /// 旧会话的询问（agents.md §4.1.2，工作线 F72）。
    fn detached_asks(
        &self,
    ) -> futures_util::stream::BoxStream<'static, rust_cli_kernel_api::orchestration::DetachedEvent>
    {
        self.detached.subscribe()
    }

    async fn resolve_detached(
        &self,
        interaction: &rust_cli_kernel_api::ids::InteractionId,
        answer: rust_cli_kernel_api::orchestration::Answer,
    ) -> Result<(), KernelError> {
        self.detached.resolve(interaction, answer).await
    }

    async fn open_session(
        &self,
        session: &SessionId,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        self.open_session_as(session, StartSource::Resume).await
    }

    async fn create_session_as(
        &self,
        request: CreateSession,
        start: StartSource,
    ) -> Result<SessionId, KernelError> {
        self.create_in(request, start, None, false).await
    }

    async fn create_session_in_worktree(
        &self,
        request: CreateSession,
        worktree: EnvPath,
        branch: Option<String>,
    ) -> Result<SessionId, KernelError> {
        self.create_in(
            request,
            StartSource::Startup,
            Some((worktree, branch)),
            false,
        )
        .await
    }

    async fn create_prepared_session(
        &self,
        request: CreateSession,
    ) -> Result<SessionId, KernelError> {
        self.create_in(request, StartSource::Startup, None, true)
            .await
    }

    async fn open_session_as(
        &self,
        session: &SessionId,
        start: StartSource,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        self.open_in(session, start, false).await
    }

    async fn freeze_incognito(
        &self,
        session: &SessionId,
        profile: rust_cli_kernel_api::incognito::IncognitoProfile,
    ) -> Result<(), KernelError> {
        // The row first: a session whose profile could not be stored never runs gated in memory only.
        self.ports.store.set_incognito(session, &profile).await?;
        self.incognito.record(session, Some(profile));
        Ok(())
    }

    async fn open_prepared_session(
        &self,
        session: &SessionId,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        self.open_in(session, StartSource::Resume, true).await
    }

    async fn authorize_app_tool(
        &self,
        call: rust_cli_kernel_api::app_tool::AppToolCall,
    ) -> Result<serde_json::Value, rust_cli_kernel_api::app_tool::AppToolError> {
        self.authorize_app(call).await
    }

    async fn mcp_elicitation(
        &self,
        call: rust_cli_kernel_api::app_tool::ElicitationCall,
    ) -> Result<serde_json::Value, KernelError> {
        self.elicit_mcp(call).await
    }

    async fn sample_model(
        &self,
        call: rust_cli_kernel_api::sampling::SamplingCall,
    ) -> Result<
        rust_cli_kernel_api::sampling::SamplingReply,
        rust_cli_kernel_api::sampling::SamplingError,
    > {
        self.sample(call).await
    }

    async fn record_side_model_call(
        &self,
        session: &SessionId,
        call: rust_cli_kernel_api::metering::ModelCall,
    ) -> Result<(), KernelError> {
        let Some(open) = self.settled(session).await else {
            return Err(KernelError::NotFound {
                session: session.clone(),
            });
        };
        open.record_side_call(call).await
    }

    async fn list_sessions(
        &self,
        filter: SessionFilter,
    ) -> Result<Vec<SessionSummary>, KernelError> {
        self.ports
            .store
            .list(filter)
            .await
            .map_err(KernelError::from)
    }

    /// `v4/conversation/contextComposition`: read from the store the main loop writes. No session is opened or restored.
    async fn context_composition(
        &self,
        session: &SessionId,
        selection: Option<ModelSelection>,
    ) -> Result<Option<rust_cli_kernel_api::context_composition::CompositionAnswer>, KernelError>
    {
        use rust_cli_kernel_api::context_composition::{CompositionAnswer, CompositionPhase};
        // Existing-only: a session that is not open is answered as absent, not restored.
        let Some(handle) = self.settled(session).await else {
            return Ok(None);
        };
        let view = handle.view().await?;
        let selection = selection.unwrap_or_else(|| view.selection.clone());
        let (revision, record) = self.compositions.snapshot(session);
        let context_window = self
            .usage
            .model
            .capabilities(&selection)
            .await
            .map(|found| found.context_window);
        // A measured request answers only for the model it was sent to (the reasoning level does not count).
        if let Some(record) = record.filter(|found| {
            found.provider_id == selection.provider && found.model_id == selection.model
        }) {
            return Ok(Some(CompositionAnswer {
                revision,
                phase: CompositionPhase::Request,
                record,
                context_window,
            }));
        }
        let mode = ExecutionState::from_parts(view.mode, view.plan).effective();
        let breakdown = self
            .usage
            .composition_draft(
                session,
                &view.meta.workspace,
                mode,
                &selection,
                &view.messages,
            )
            .await?;
        let record = rust_cli_query::composition::record(
            &selection.provider,
            &selection.model,
            self.ports.clock.now_ms(),
            &breakdown,
        );
        Ok(Some(CompositionAnswer {
            revision,
            phase: CompositionPhase::DraftPreview,
            record,
            context_window,
        }))
    }

    fn context_composition_changes(
        &self,
    ) -> Option<
        tokio::sync::broadcast::Receiver<
            rust_cli_kernel_api::context_composition::CompositionChange,
        >,
    > {
        Some(self.compositions.subscribe())
    }

    /// `/context`（context-usage.md §2）：有会话时按会话 actor 的当前视图（历史、模型、模式），只读。
    async fn context_usage(
        &self,
        query: rust_cli_kernel_api::context_usage::ContextUsageQuery,
    ) -> Result<rust_cli_kernel_api::context_usage::ContextUsage, KernelError> {
        let Some(session) = &query.session else {
            return self.usage.analyze(query, &[]).await;
        };
        let view = self.open_session(session).await?.view().await?;
        let query = rust_cli_kernel_api::context_usage::ContextUsageQuery {
            selection: view.selection,
            // 判决用的模式（plan 开时是 plan，修复线 F20）。
            mode: ExecutionState::from_parts(view.mode, view.plan).effective(),
            execution_worktree: view.execution_worktree,
            ..query
        };
        self.usage.analyze(query, &view.messages).await
    }

    /// `@` 补全的文件清单（tui-input.md §1.2）：执行环境从工作区根遍历（遵守忽略规则）。
    async fn workspace_files(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
    ) -> Result<Vec<String>, KernelError> {
        let request = rust_cli_kernel_api::env_files::ListFiles {
            cwd: workspace.root.clone(),
        };
        self.machine()
            .search()
            .list_files(workspace, request)
            .await
            .map(|list| list.files)
            .map_err(|error| KernelError::Failed {
                message: error.to_string(),
            })
    }

    /// `-p` 的 stream-json 的 system/init：会话可用的工具、agent 与 skill（headless.md §3.3）。
    async fn session_catalog(
        &self,
        query: rust_cli_kernel_api::catalog::CatalogQuery,
    ) -> Result<rust_cli_kernel_api::catalog::SessionCatalog, KernelError> {
        Ok(catalog::catalog(&self.usage, &query).await)
    }

    /// 工作区的 agent 类型（agents.md §8 的 PT 增量）：不要会话。
    async fn agent_definitions(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
    ) -> Vec<rust_cli_kernel_api::catalog::AgentInfo> {
        catalog::agents(&self.usage, workspace).await
    }

    /// `/mcp`、`/status`：ext 的连接管理给出的状态（tui-display.md §3.4）。
    async fn mcp_servers(&self) -> Vec<rust_cli_kernel_api::manage::McpServerInfo> {
        self.ext.mcp().server_infos()
    }

    /// Fork: the statuses of the session's workspace group (print/system-init and the mobile web
    /// remote read them for the session that is running).
    async fn mcp_servers_for(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
    ) -> Vec<rust_cli_kernel_api::manage::McpServerInfo> {
        self.ext.mcp_for_session(session).server_infos()
    }

    /// `/plan open`：计划文件的位置（与 ExitPlanMode 同一个来源）与它有没有内容（tui-manage.md §8）。
    async fn plan_file(
        &self,
        query: rust_cli_kernel_api::manage::PlanFileQuery,
    ) -> Result<rust_cli_kernel_api::manage::PlanFile, KernelError> {
        directory::plan_file(
            self.machine().info().as_ref(),
            self.machine().files().as_ref(),
            &query,
        )
        .await
    }

    /// `/cd <path>`：检查路径，有会话时经会话 actor 换工作目录（tui-manage.md §7.1）。
    async fn change_directory(
        &self,
        request: rust_cli_kernel_api::manage::ChangeDirectory,
    ) -> Result<rust_cli_kernel_api::manage::DirectoryChanged, KernelError> {
        directory::change(self, request).await
    }

    /// `/mcp reconnect|enable|disable`：经 ext 的连接管理（tui-manage.md §6.1）。
    /// Fork (specs/fork-rust-workspace-plugins-mcp.md, "As built: layer reload"): an enable/disable
    /// follows a config write the caller committed (the TUI persists `enabled` first), so the
    /// control's workspace layer re-reads past the loaded-slot reuse and its group re-merges with
    /// the new enabled state — the same reload path as the App's trust writes, and the
    /// shared-runtime equivalent of Node's per-app config re-read. Reconnect writes no config, so
    /// it does not reload; the process manager keeps restarting only the servers it owns.
    async fn mcp_control(
        &self,
        control: rust_cli_kernel_api::manage::McpControl,
    ) -> Result<Vec<rust_cli_kernel_api::manage::McpServerInfo>, KernelError> {
        let infos = self
            .ext
            .mcp()
            .control(control.action, &control.servers)
            .await;
        if matches!(
            control.action,
            rust_cli_kernel_api::manage::McpAction::Enable
                | rust_cli_kernel_api::manage::McpAction::Disable
        ) {
            self.reload_workspace_layer(&control.workspace).await;
        }
        Ok(infos)
    }

    /// 存储的只读查询与前端记录（审查 K7）：同一个存储适配器，不经会话 actor（这些都不是会话状态）。
    fn queries(&self) -> Arc<dyn rust_cli_kernel_api::store::StoreQueries> {
        self.ports.store.clone()
    }

    fn artifacts(&self) -> Option<Arc<dyn rust_cli_kernel_api::store::ArtifactStore>> {
        Some(self.ports.artifacts.clone())
    }

    /// 活动统计（usage.md §5）：今天与本地日的偏移取自注入的时钟，聚合在存储。
    async fn activity(
        &self,
        range: rust_cli_kernel_api::metering::ActivityRange,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, KernelError> {
        let clock = &self.ports.clock;
        let query = rust_cli_kernel_api::metering::ActivityQuery {
            range,
            today: clock.today(),
            utc_offset_minutes: clock.utc_offset_minutes(clock.now_ms()),
        };
        self.ports
            .store
            .activity(query)
            .await
            .map_err(KernelError::from)
    }

    /// ← 会话面板：库里的会话合并本进程里打开着的会话的实时状态（tui-panels.md §2.1）。
    async fn workspace_sessions(
        &self,
        filter: SessionFilter,
    ) -> Result<Vec<rust_cli_kernel_api::panels::WorkspaceSession>, KernelError> {
        self.overview(filter).await
    }

    /// ← 项目页与 `/resume` 页（修复线 F29，tui-panels.md §2.1）。
    async fn project_sessions(
        &self,
        query: rust_cli_kernel_api::store::SessionQuery,
    ) -> Result<rust_cli_kernel_api::panels::ProjectSessions, KernelError> {
        self.projects(query).await
    }

    async fn set_presence(
        &self,
        session: &SessionId,
        presence: rust_cli_kernel_api::peers::PeerPresence,
    ) {
        self.peers.port.set_presence(session, presence).await;
    }

    async fn stop_peer(
        &self,
        address: &rust_cli_kernel_api::peers::PeerAddress,
    ) -> Result<(), KernelError> {
        self.peers
            .port
            .stop(address)
            .await
            .map_err(|error| KernelError::Failed {
                message: error.to_string(),
            })
    }

    async fn rename_session(&self, session: &SessionId, title: String) -> Result<(), KernelError> {
        self.rename(session, title).await
    }

    async fn delete_session(&self, session: &SessionId) -> Result<(), KernelError> {
        self.delete(session).await
    }

    fn running_agent_sessions(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        self.agents.running_agent_sessions(sessions)
    }

    /// Fork (W7-6): the sessions among `sessions` with a live workflow run in the residency ledger.
    fn live_run_sessions(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        sessions
            .iter()
            .filter(|session| self.residency.live_runs(session.as_str()) > 0)
            .cloned()
            .collect()
    }

    /// Fork (W7-6): the shutdown drain, on the blocking pool (its waits must not hold a tokio worker).
    async fn drain_live_runs(&self) -> Vec<String> {
        let residency = self.residency.clone();
        match tokio::task::spawn_blocking(move || residency.drain()).await {
            Ok(errors) => errors.iter().map(|error| format!("{error:#}")).collect(),
            Err(error) => vec![format!("the residency drain did not finish: {error}")],
        }
    }

    /// Fork: `session/eraseTree` erased these sessions (their runtimes already closed). The agents stop their notice
    /// forwarders; every machine forgets them, cancelling their background commands and dropping pending notices, as
    /// session close does on exit (session crate `closing.rs`) and as Node's runtime close does.
    async fn sessions_erased(&self, sessions: Vec<SessionId>) {
        self.agents.sessions_erased(&sessions);
        let registry = &self.ports.environments;
        let primary = registry.primary_machine();
        for session in &sessions {
            if let Err(error) = primary.commands().close_session(session, true).await {
                tracing::warn!(%error, %session, "the environment could not forget an erased session");
            }
        }
        for remote in registry.machines().machines {
            let name = rust_cli_kernel_api::ids::MachineName::new(remote.name);
            let Some(machine) = registry.machine(&name) else {
                continue;
            };
            let reconnecting = registry.reconnecting(&name);
            let sessions = sessions.clone();
            let close = async move {
                for session in &sessions {
                    if let Err(error) = machine.commands().close_session(session, true).await {
                        tracing::warn!(%error, %session, machine = %name, "a remote machine could not forget an erased session");
                    }
                }
            };
            // A reconnecting machine is not awaited (as in `closing.rs`): the close goes out when it is back.
            if reconnecting {
                drop(self.scope.spawner().spawn("forget-erased-sessions", close));
            } else {
                close.await;
            }
        }
    }

    async fn session_snapshot(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::session_api::SessionView, KernelError> {
        self.snapshot(session).await
    }

    /// `/hooks`：hooks 引擎当前快照里的配置（tui-display.md §3.5）。
    async fn hooks(&self) -> Vec<rust_cli_kernel_api::manage::HookEntry> {
        self.hooks.entries()
    }

    /// `/diff` 的未提交改动：执行环境里 git 的原始输出（tui-manage.md §4.1）。
    async fn uncommitted_diff(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
    ) -> Result<rust_cli_kernel_api::env_git::GitDiff, KernelError> {
        let request = rust_cli_kernel_api::env_git::GitDiffRequest {
            cwd: workspace.root.clone(),
        };
        // `/diff` 看会话主 env 上的仓库（deployment.md §10）。
        self.machine()
            .git()
            .git_diff(workspace, request)
            .await
            .map_err(|error| KernelError::Failed {
                message: error.to_string(),
            })
    }

    /// `/export <文件名>`：经执行环境写文件（tui-manage.md §3）。
    async fn write_export(
        &self,
        file: rust_cli_kernel_api::manage::ExportFile,
    ) -> Result<String, KernelError> {
        export::write(
            self.machine().info().as_ref(),
            self.machine().files().as_ref(),
            &self.operations,
            file,
        )
        .await
    }

    /// `/permissions` 的列表（tui-manage.md §1.1）。
    async fn permission_rules(
        &self,
        query: rust_cli_kernel_api::permission::PermissionRulesQuery,
    ) -> Result<Vec<rust_cli_kernel_api::permission::SourcedRule>, KernelError> {
        permissions::listing(&self.gate, self.ports.store.as_ref(), &query).await
    }

    /// `/permissions` 的修改：落库后换上新快照（tui-manage.md §1.1）。
    async fn change_permission_rules(
        &self,
        change: rust_cli_kernel_api::permission::PermissionRulesChange,
    ) -> Result<Vec<rust_cli_kernel_api::permission::SourcedRule>, KernelError> {
        permissions::change(&self.gate, self.ports.store.as_ref(), change).await
    }

    /// Fork (desktop App): the Composer skill reference catalog (Node `skill-reference-catalog.ts`).
    async fn skill_references(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
    ) -> Vec<rust_cli_kernel_api::user_command::SkillReference> {
        self.ext.skills().references(workspace).await
    }

    /// TUI 的斜杠补全：ext 给出的可调用 skill（ext.md §2.7）。
    async fn user_commands(
        &self,
        workspace: &rust_cli_kernel_api::env::WorkspaceRef,
    ) -> Vec<rust_cli_kernel_api::user_command::UserCommand> {
        self.ext.user_commands().commands(workspace).await
    }
}

impl LocalKernel {
    /// Opens a stored session; `held` (fork prepared execution worktree reopened before its activation) holds
    /// SessionStart until `Command::SetExecutionRoot`. A session already open keeps its own state.
    async fn open_in(
        &self,
        session: &SessionId,
        start: StartSource,
        held: bool,
    ) -> Result<Arc<dyn SessionHandle>, KernelError> {
        // 注意这里不等缺省模型（DB109 之后）：重开的会话只认库里存的选择，空缺不拿缺省补，
        // 打开路径不消费缺省——等它只会白挡住没存过选择的历史会话（Node 的 resume 分支同样不等）。
        // 修复（F33，session-lifecycle.md §3.3.1）：以前表里有这个会话就直接给出句柄，它正在关闭时（actor 已退出、
        // 还没移出表）打开拿到的是死句柄，`view()` 报 `the session is closed`；两个并发的打开还会各自冷加载。现在
        // 关闭中、加载中的等它换掉；没有条目时登记 Loading，由这个调用冷加载（失败或被丢下时守卫移出 Loading）。
        let _loading = match self.claim(session).await {
            table::Claim::Open(open) => return Ok(open),
            table::Claim::Load(loading) => loading,
        };
        // Fork: the runtime presence comes before the cold load (Node `materializeSessionRecord`): from here a purge
        // elsewhere refuses, and an open of a session whose purge started fails with `session-data.deleting`
        // (specs/fork-rust-agent-parity.md "Session runtime presence on the shared database"). A failed open drops it.
        let presence = self.ports.store.register_runtime(session).await?;
        // Fork: a subagent's live run is taken before the cold load, so nothing it stores falls between the two
        // (session crate `child_live`).
        let child_live = self.agents.child_live(session);
        let loaded = self.ports.store.load(session).await?;
        // Fork: the incognito gates read the profile by session id from here on.
        self.incognito.record(session, loaded.meta.incognito);
        // Fork: the per-workspace plugin/MCP views key this session by its row's frozen workspace.
        self.workspaces
            .record(session, loaded.meta.workspace.clone());
        let layer = self
            .workspace_layer
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        layer.load(&loaded.meta.workspace).await;
        // Node 群协作会话（`permission.scope = session`）的规则只在会话行里：这个会话的判决用它代替本机项目
        // 规则集（修复线 F2，shell-permissions.md §5）。“总是允许”与改模式由存储按同一作用域落库。条目是这个调用
        // 的 Loading，期间不会有同一个会话的关闭插进来 `release` 它。
        let rules = self.ports.store.session_rules(session).await?;
        // 会话之外按会话保存的状态（判决链的会话规则、“先读后改”记录）在启动 actor 之前恢复（table.rs 的
        // `SessionScoped`，关闭时在同一处释放）。
        self.closer
            .scoped
            .restored(
                session,
                &loaded,
                rules.as_ref(),
                self.machine().files().as_ref(),
            )
            .await;
        let mut state = SessionState::from_loaded(loaded, self.defaults.mode, start);
        state.child_live = child_live;
        state.start_held = held;
        // Fork: a reopened top-level session adopts its persisted subagent children's notices (one forwarder each).
        // Only here, after every step that can fail or be dropped at an await, and in the same poll as `start`: an open
        // that fails leaves no actor and is never open for the agents, and no close can come before its actor exists.
        self.agents.session_opened(&state.meta);
        Ok(self.start(state, Opened::Loaded, presence))
    }

    /// Creates a session; with `execution` (fork execution worktree) the row keeps the requested workspace and the
    /// session starts in the worktree. `held` (fork prepared worktree) holds SessionStart until the
    /// activation moves the session.
    async fn create_in(
        &self,
        request: CreateSession,
        start: StartSource,
        execution: Option<(EnvPath, Option<String>)>,
        held: bool,
    ) -> Result<SessionId, KernelError> {
        // 工作线 F140（performance.md §12.3）：先等新会话的缺省模型定下。TUI 不等目录就画第一帧，缺省模型在后台选；
        // 这里是唯一的等待点，所以回合都在它定下之后（任务工具的开关、旁路模型的兜底读的都是定下的值）。
        self.defaults.selection.settled().await;
        let id = request.id.unwrap_or_else(|| self.ports.ids.session());
        let mut meta = SessionMeta {
            id: id.clone(),
            kind: SessionKind::Interactive,
            parent: None,
            workspace: request.workspace,
            title: String::new(),
            // 顶层会话的链路 ID 取会话 ID；子会话、子代理继承父会话的链路 ID。
            trace: TraceId::new(id.as_str()),
            created_at_ms: self.ports.clock.now_ms(),
            incognito: request.incognito,
        };
        // Fork: as `open_in`, the presence comes before the row.
        let presence = self.ports.store.register_runtime(&id).await?;
        self.ports.store.create(meta.clone()).await?;
        self.incognito.record(&id, meta.incognito);
        // Fork: an execution worktree runs the session in the worktree, and its workspace group
        // must bind that root from the start — a relative user-server cwd resolves inside the
        // worktree, and a cold reopen (which substitutes the stored execution directory) selects
        // the same group. The meta's own root change stays below, where it always was.
        let effective = match &execution {
            Some((worktree, _)) => rust_cli_kernel_api::env::WorkspaceRef {
                root: worktree.clone(),
                ..meta.workspace.clone()
            },
            None => meta.workspace.clone(),
        };
        self.workspaces.record(&id, effective.clone());
        let layer = self
            .workspace_layer
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        layer.load(&effective).await;
        let mut worktree_fact = None;
        if let Some((worktree, branch)) = execution {
            if let Err(error) = self
                .ports
                .store
                .set_execution_worktree(&id, &worktree, branch.as_deref())
                .await
            {
                if let Err(cleanup) = self.ports.store.delete(&id).await {
                    tracing::warn!(error = %cleanup, "removing the refused worktree session failed");
                }
                return Err(error.into());
            }
            worktree_fact = Some(rust_cli_kernel_api::session_ops::ExecutionWorktreeFact {
                path: worktree.clone(),
                workspace: std::mem::replace(&mut meta.workspace.root, worktree),
                branch,
                missing: false,
            });
        }
        // 执行状态（修复线 F20）：单值的 `plan` 是“plan 开、default”，另记的 `plan` 打开 plan。
        let execution = ExecutionState::from_parts(request.mode, request.plan);
        let batch = FactBatch {
            owner_epoch: OwnerEpoch::LOCAL,
            command: None,
            facts: vec![
                Fact::ModelSelected {
                    selection: request.selection.clone(),
                },
                Fact::ExecutionChanged { state: execution },
            ],
            turn: None,
        };
        self.ports.store.commit(&id, batch).await?;
        let mut state = SessionState::created(meta, request.selection, execution, start);
        state.start_held = held;
        state.execution_worktree = worktree_fact;
        // Fork: a created top-level session is open for the agents' notice forwarders, as an opened one is (after
        // the fallible steps, in the same poll as `start`).
        self.agents.session_opened(&state.meta);
        self.start(state, Opened::Created, presence);
        Ok(id)
    }
}
