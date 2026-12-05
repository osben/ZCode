//! 上下文组装（docs/specs/rust-cli/context.md）。
//!
//! - system prompt 段落（[`system`]）：文本来自 `packages/rust-cli/prompts/`（套产品名
//!   替换表），按固定的顺序与条件拼接；
//! - 每一步的 attachment：环境段（[`environment`]，事实经执行环境端口取）、模型身份、清单
//!   （[`listings`]）、nested memory（[`nested`]）、剩余 token、规则文件（[`instructions`]，加载见
//!   [`rules`] / [`rules_load`]）、会话上下文（[`session_context`]）、日期、署名（[`announce`]）、
//!   计划模式（[`plan_mode`]）、bypass 模式的宣布（[`auto_mode`]）。它们
//!   作为消息落库，resume 后原样重放；发给模型时的位置由 query 的 normalize 决定。

mod analysis;
mod announce;
mod auto_mode;
mod auxiliary;
mod changed;
mod communication;
#[cfg(test)]
mod communication_tests;
mod config;
mod desktop;
#[cfg(test)]
mod desktop_flow_tests;
mod directory;
mod environment;
#[cfg(test)]
mod environment_desktop_tests;
mod input_reminders;
mod instructions;
mod invoked;
mod language;
#[cfg(test)]
mod language_golden_tests;
#[cfg(test)]
mod language_tests;
mod listings;
mod machines;
mod mcp;
mod nested;
mod nested_node;
mod nested_node_history;
mod nested_node_paths;
mod nested_node_read;
mod plan_mode;
mod post_compact;
mod project_memory;
mod render;
mod rules;
mod rules_frontmatter;
mod rules_load;
mod rules_markdown;
mod rules_node;
mod session_context;
mod silent;
mod subagent;
mod system;
mod system_keys;
#[cfg(test)]
mod system_keys_flow_tests;
mod task_reminder;
#[cfg(test)]
mod worktree_tests;

/// Fork (slice 5): the attachment source of the reminder a finished dream leaves (Node `memory_update`).
pub const MEMORY_UPDATE: &str = "memory_update";

use std::sync::Arc;

use crate::desktop::DesktopFacts;

use async_trait::async_trait;
use rust_cli_base::late::Late;
use rust_cli_kernel_api::agents::TaskReader;
use rust_cli_kernel_api::clock::{Clock, Ids};
use rust_cli_kernel_api::env::EnvFacts;
use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::env_registry::EnvironmentRegistry;
use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::incognito::{IncognitoKey, IncognitoProfiles};
use rust_cli_kernel_api::listing::{ListingEntry, ListingSource, Listings};
use rust_cli_kernel_api::lsp::{CodeIntelligence, DIAGNOSTICS_SOURCE};
use rust_cli_kernel_api::machine::Git;
use rust_cli_kernel_api::machine::{EnvInfo, Files, Shell};
use rust_cli_kernel_api::message::{AttachmentMessage, Message, SystemMessage};
use rust_cli_kernel_api::model::QuerySource;
use rust_cli_kernel_api::nested_instructions::{NestedCall, NestedReservation};
use rust_cli_kernel_api::orchestration::{
    BuiltContext, ContextBuilder, ContextRequest, OrchestrationError,
};
use rust_cli_kernel_api::tool::ChangedFiles;
use rust_cli_prompts::{models, reminder};
use serde_json::Value;

pub use analysis::{Analysis, MemoryFile, PromptSection};
pub use config::{
    Attribution, CommunicationPrompt, ContextConfig, DesktopContext, InstructionLookup,
    OutputStyle, Surface,
};

use crate::instructions::{Lookup, Memo};
use crate::project_memory::{Loaded, MemoryView, Projects};
use crate::render::since_boundary;
use crate::rules::{RuleFile, Scope};
use crate::system::{AGENT_TOOL, BASH_TOOL, PromptFacts, SKILL_TOOL, system_blocks};

/// 组装上下文需要的端口。上下文都在本机：会话的工作区、规则文件、自动记忆与 git 状态都经本机的端口读
/// （runtime 从注册表的本机取，remote-exec.md §3、§15.8.1）。
#[derive(Clone)]
pub struct ContextPorts {
    /// 环境事实（环境段、规则文件的层级）与路径事实（计划文件）。
    pub info: Arc<dyn EnvInfo>,
    /// 规则文件、自动记忆的 MEMORY.md、计划文件是否存在。
    pub files: Arc<dyn Files>,
    /// 会话的 shell 当前目录（环境段、nested memory）。
    pub shell: Arc<dyn Shell>,
    /// 会话上下文的 git 状态。
    pub git: Arc<dyn Git>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn Ids>,
    pub listings: Arc<dyn ListingSource>,
}

/// 还没有接入任何清单来源时用它：延迟工具、agent、skill 都为空，不发对应的 attachment。
pub struct NoListings;

#[async_trait]
impl ListingSource for NoListings {
    async fn listings(&self, _request: &ContextRequest) -> Result<Listings, OrchestrationError> {
        Ok(Listings::default())
    }
}

/// Fork: Node's execution worktree section for this request (`# Environment` and one line), from the session's fact the
/// query loop carries (specs/fork-rust-execution-worktree-context.md). None for a plain session.
pub(crate) fn worktree_section(request: &ContextRequest) -> Option<String> {
    let fact = request.execution_worktree.as_ref()?;
    rust_cli_prompts::worktree::section(
        fact.path.as_str(),
        fact.workspace.as_str(),
        fact.branch.as_deref(),
        fact.missing,
    )
}

pub struct PromptAssembler {
    ports: ContextPorts,
    config: ContextConfig,
    /// 规则文件的读取缓存（context.md §11.5）。
    rules: Memo,
    /// nested memory 去重的增量计算（context.md §11.6，修复线 F6）。
    nested: nested::Seen,
    /// Fork: the stat misses of Node's nested AGENTS.md discovery, by session (specs/fork-rust-nested-agents-md.md).
    nested_misses: nested_node::Misses,
    /// 读过的文件在磁盘上被改动（tools-files.md §4.1）：readFileState 的 owner 给出；没有时不查。
    changed: Option<Arc<dyn ChangedFiles>>,
    /// Fork: the language-server runtime's post-edit diagnostics (specs/fork-rust-lsp.md); the app-server gives it.
    code: Option<Arc<dyn CodeIntelligence>>,
    /// 任务提醒读的任务清单（agents.md §7.4）：agents 建好之后由 runtime 接上一次（组装的晚绑定，base 的 `late::Late`）；
    /// 没有时不提醒。
    tasks: Late<Arc<dyn TaskReader>>,
    /// 连上的远端机器（R3，remote-exec.md §20.5.3）：机器清单提醒读它的快照；没有时不提醒。
    machines: Option<Arc<dyn EnvironmentRegistry>>,
    /// Fork: incognito profiles by session (specs/fork-rust-agent-parity.md, "Incognito sessions"); the prompt and
    /// announcement gates read the request's session.
    incognito: IncognitoProfiles,
    /// Fork: Gen UI output directories already created (Node creates its one once, at context initialization).
    gen_ui_dirs: desktop::Directories,
    /// Fork (specs/fork-rust-project-memory.md, slice 2): the project memory profile of the desktop app-server. Without it
    /// the process wide `memory_dir` of the config is the auto profile.
    memory_roots: Option<Arc<dyn rust_cli_kernel_api::project_memory::MemoryRoots>>,
    /// Fork (slice 5): the one-shot `memory_update` reminders a finished dream leaves for a session's next request.
    memory_updates: Option<Arc<rust_cli_kernel_api::dream::MemoryUpdates>>,
    /// Fork: where the announced index is recorded as read.
    read_seed: Option<Arc<dyn rust_cli_kernel_api::project_memory::ReadSeed>>,
    /// Fork: the open answers of `memory_roots`, by session.
    projects: Projects,
    /// Fork (specs/fork-rust-communication-prompt.md): the desktop app-server's system prompt overrides, frozen per session.
    prompt_overrides: Option<Arc<dyn rust_cli_kernel_api::prompt_overrides::PromptOverrides>>,
    /// Fork (specs/fork-rust-reply-language.md): the Host's reply language, read on every collection of the main thread's
    /// input attachments; only the desktop app-server has one.
    reply_language: Option<Arc<dyn rust_cli_kernel_api::reply_language::ReplyLanguageSource>>,
}

/// 当步 attachment 属于哪个循环（docs/specs/rust-cli/agents.md §4.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Thread<'a> {
    Main,
    /// 子代理，带 agent 类型。
    Subagent(&'a str),
}

impl<'a> Thread<'a> {
    /// 这次请求属于哪个循环：主线程或子代理；摘要与旁路请求不是（没有当步的 attachment）。`QuerySource` 到 `Thread`
    /// 的映射只在这里（工作线 F131：以前 `build` 与 `turn_attachments` 各写一份）。
    fn of(source: &'a QuerySource) -> Option<Self> {
        match source {
            QuerySource::MainThread => Some(Thread::Main),
            QuerySource::Subagent(agent_type) => Some(Thread::Subagent(agent_type)),
            QuerySource::Compact | QuerySource::Side(_) => None,
        }
    }
}

/// 最近一次压缩边界的 ID：规则缓存按它失效。
fn last_boundary(history: &[Message]) -> Option<MessageId> {
    history.iter().rev().find_map(|message| match message {
        Message::System(SystemMessage::CompactBoundary(boundary)) => Some(boundary.id.clone()),
        _ => None,
    })
}

impl PromptAssembler {
    /// 会话关闭（session-lifecycle.md §3.3）：释放这个会话的规则文件缓存。
    pub fn session_closed(&self, session: &rust_cli_kernel_api::ids::SessionId) {
        self.rules.forget(session);
        self.projects.forget(session);
        if let Some(overrides) = &self.prompt_overrides {
            overrides.forget(session);
        }
        self.nested.forget(session);
        self.nested_misses.forget(session);
        if let Some(code) = &self.code {
            code.session_closed(session);
        }
    }

    pub fn new(ports: ContextPorts, config: ContextConfig) -> Self {
        Self {
            ports,
            config,
            rules: Memo::default(),
            nested: nested::Seen::default(),
            nested_misses: nested_node::Misses::default(),
            changed: None,
            code: None,
            tasks: Late::new(),
            machines: None,
            incognito: IncognitoProfiles::default(),
            gen_ui_dirs: desktop::Directories::default(),
            memory_roots: None,
            memory_updates: None,
            read_seed: None,
            projects: Projects::default(),
            prompt_overrides: None,
            reply_language: None,
        }
    }

    /// Fork: what the environment announcement says about the desktop for this request (Node `withDesktopContext`):
    /// Some when the app-server runs with `--surface desktop` and the request is a main-thread request of a session
    /// with the default system prompt and an incognito profile that keeps `harness` (Node adds its `desktop_context`
    /// section under exactly these conditions). A Gen UI directory is named only after it exists: like Node
    /// (`ensureGenUiOutputDirectory`), a failure to create it fails the request instead of sending the model elsewhere.
    async fn desktop_facts(
        &self,
        request: &ContextRequest,
    ) -> Result<Option<DesktopFacts>, OrchestrationError> {
        // Node children do not inherit the presentation surface or the Gen UI root: no request of a child session
        // (its own steps, and its auto-compaction, which keeps the agent id but runs as `QuerySource::Compact` through
        // this assembler) names or creates a directory. The node_desktop app-server has no fork subagent.
        if request.agent.is_some() || matches!(request.source, QuerySource::Subagent(_)) {
            return Ok(None);
        }
        let Some(desktop) = self.config.desktop.as_ref() else {
            return Ok(None);
        };
        if self.prompt_overrides(request).0.is_some()
            || self.excludes(request, IncognitoKey::Harness)
        {
            return Ok(None);
        }
        let directory = self
            .gen_ui_dirs
            .for_session(
                desktop,
                self.ports.files.as_ref(),
                &request.workspace,
                request.session.as_str(),
            )
            .await?;
        Ok(Some(DesktopFacts { directory }))
    }

    /// 接上执行环境的注册表：连上、断开远端机器时发机器清单提醒（remote-exec.md §20.5.3）。
    #[must_use]
    pub fn with_machines(mut self, registry: Arc<dyn EnvironmentRegistry>) -> Self {
        self.machines = Some(registry);
        self
    }

    /// 接上任务提醒读的任务清单（agents 依赖 context，所以建好 agents 之后再接；只接一次）。
    pub fn bind_tasks(&self, tasks: Arc<dyn TaskReader>) {
        if self.tasks.bind(tasks).is_err() {
            tracing::error!("the task list reader was bound twice; keeping the first");
        }
    }

    /// 接上“读过的文件被改动”的查询（runtime 给 readFileState 的 owner）。
    #[must_use]
    pub fn with_changed_files(mut self, changed: Arc<dyn ChangedFiles>) -> Self {
        self.changed = Some(changed);
        self
    }

    /// Fork: the language-server runtime asked for the post-edit diagnostics of each main-thread request.
    #[must_use]
    pub fn with_code_intelligence(mut self, code: Option<Arc<dyn CodeIntelligence>>) -> Self {
        self.code = code;
        self
    }

    /// Fork: the incognito profiles the gates read (the runtime's one owner).
    pub fn with_incognito(mut self, incognito: IncognitoProfiles) -> Self {
        self.incognito = incognito;
        self
    }

    /// Fork: the request's session is incognito and does not keep `key`.
    pub(crate) fn excludes(&self, request: &ContextRequest, key: IncognitoKey) -> bool {
        self.incognito.excludes(&request.session, key)
    }

    /// Fork: the configured output style, unless the session is incognito without `outputStyle`.
    pub(crate) fn output_style(&self, request: &ContextRequest) -> Option<&config::OutputStyle> {
        self.config
            .output_style
            .as_ref()
            .filter(|_| !self.excludes(request, IncognitoKey::OutputStyle))
    }

    /// Fork: `--system-prompt` and `--append-system-prompt`, unless the session is incognito without
    /// `systemPromptOverrides`.
    pub(crate) fn prompt_overrides(
        &self,
        request: &ContextRequest,
    ) -> (Option<&str>, Option<&str>) {
        if self.excludes(request, IncognitoKey::SystemPromptOverrides) {
            return (None, None);
        }
        (
            self.config.custom_system_prompt.as_deref(),
            self.config.append_system_prompt.as_deref(),
        )
    }

    fn scope<'a>(&'a self, request: &'a ContextRequest, facts: &EnvFacts) -> Scope<'a> {
        Scope {
            files: self.ports.files.as_ref(),
            workspace: &request.workspace,
            style: PathStyle::of_platform(&facts.platform),
            cwd: request.workspace.root.as_str().to_owned(),
            home: facts.home.as_ref().map(|home| home.as_str().to_owned()),
            lookup: self.config.instruction_lookup,
        }
    }

    /// 读一次规则文件（启动时的层级加自动记忆），不经缓存。Fork: `memory` is the request's memory profile; the project
    /// profile's index read also reports a file that could not be read and what to seed into the read state.
    async fn load_rule_files(
        &self,
        request: &ContextRequest,
        facts: &EnvFacts,
        memory: Option<&MemoryView>,
    ) -> Loaded {
        // Fork: the desktop profile remembers the instruction files it could not read (Node `unreadableInstructionPaths`).
        let recorder = project_memory::Recording::new(self.ports.files.as_ref());
        let mut scope = self.scope(request, facts);
        if self.memory_roots.is_some() {
            scope.files = &recorder;
        }
        // Fork: incognito without `projectInstructions` reads no rule files; the auto-memory index follows `memory`.
        let mut loaded = Loaded {
            files: if self.excludes(request, IncognitoKey::ProjectInstructions) {
                Vec::new()
            } else {
                scope.startup(&facts.platform).await
            },
            ..Loaded::default()
        };
        match memory {
            Some(MemoryView::Auto(dir)) => {
                if let Some(memory) = scope.auto_memory(dir).await {
                    loaded.files.push(memory);
                }
            }
            Some(MemoryView::Project(project)) => {
                loaded.add_index(scope.project_index(project).await);
            }
            None => {}
        }
        for path in recorder.failed() {
            if !loaded.unreadable.contains(&path) {
                loaded.unreadable.push(path);
            }
        }
        loaded
    }

    /// 本会话当前边界窗口的规则文件：缓存命中直接用，否则读一次（context.md §11.5）。Fork: a read of the project index
    /// seeds the session's read state, at the session's start and at each compaction boundary (Node reads the index at
    /// context initialization and again at each compaction).
    async fn rule_files(
        &self,
        request: &ContextRequest,
        facts: &EnvFacts,
        boundary: Option<MessageId>,
    ) -> (Arc<Vec<RuleFile>>, instructions::Reason) {
        let reason = match self.rules.lookup(&request.session, boundary.as_ref()) {
            Lookup::Hit(files, reason) => return (files, reason),
            Lookup::Miss(reason) => reason,
        };
        let memory = self.memory(request).await;
        let loaded = self.load_rule_files(request, facts, memory.as_ref()).await;
        // Node `rereadInstructionSources`: a file the runtime holds that cannot be read abandons the whole reread, so the
        // previous snapshot is announced again (a compaction has dropped the earlier announcement from the window).
        let held = self.rules.current(&request.session).filter(|previous| {
            loaded
                .unreadable
                .iter()
                .any(|path| previous.iter().any(|file| &file.path == path))
        });
        self.rules
            .keep_unreadable(&request.session, loaded.unreadable);
        let files = match held {
            Some(previous) => previous,
            None => {
                self.seed_index(&request.session, loaded.seed);
                Arc::new(loaded.files)
            }
        };
        let session = request.session.clone();
        self.rules.store(session, boundary, files.clone(), reason);
        (files, reason)
    }

    fn attachment(&self, source: &str, (text, data): (String, Value)) -> AttachmentMessage {
        AttachmentMessage {
            id: self.ports.ids.message(),
            source: source.to_owned(),
            text: reminder::wrap(&text),
            data,
        }
    }

    /// 执行环境的事实（规则文件与会话上下文按项目根）。暂时给不出（例如还没实现、远端断开）时为 None：
    /// 环境段、规则文件与会话上下文都按增量发，下一次拿到事实后会补上。
    async fn facts(&self, request: &ContextRequest) -> Option<EnvFacts> {
        match self.ports.info.facts(&request.workspace).await {
            Ok(facts) => Some(facts),
            Err(error) => {
                tracing::warn!(%error, "environment facts unavailable; skipping the environment, instructions and session context");
                None
            }
        }
    }

    /// 环境段显示的事实：主工作目录是 shell 的当前目录（Bash `cd` 之后跟着变）；规则文件与
    /// 会话上下文仍按项目根（`facts.cwd`）。shell 状态总是查一次（与以前每一步的组装
    /// 相同，执行环境按查询推进后台命令的状态）。
    async fn shown_facts(
        &self,
        request: &ContextRequest,
        facts: Option<&EnvFacts>,
    ) -> Option<EnvFacts> {
        let shell_cwd = self
            .ports
            .shell
            .shell_state(&request.workspace, &request.session)
            .await
            .ok()
            .map(|state| state.cwd);
        facts.map(|facts| EnvFacts {
            cwd: shell_cwd.unwrap_or_else(|| facts.cwd.clone()),
            ..facts.clone()
        })
    }

    /// 当步的 attachment（顺序：环境、模型、清单、nested memory、skill、计划模式、
    /// 静默提醒、剩余 token）。主循环在运行开始与每个工具轮结束时调（query.md §1.1）。`session` 是全部历史
    /// （skill 清单的“已宣布”跨压缩保留，context.md §4），`history` 是最近一次压缩边界之后的部分，`boundary`
    /// 是那条边界。
    ///
    /// 子代理（修复线 F16，agents.md §4.3）在每个工具轮结束时用同一组：子循环与主循环是同一个循环，
    /// 只给主线程的一组与静默提醒不发；环境段按子会话的当前目录（派生时的目录）；剩余 token
    /// 不重新锚定。
    async fn turn_group(
        &self,
        (request, thread): (&ContextRequest, Thread<'_>),
        (session, history): (&[Message], &[Message]),
        boundary: Option<MessageId>,
        (listings, mcp_instructions): (&Listings, &[ListingEntry]),
        desktop: Option<&DesktopFacts>,
    ) -> Vec<AttachmentMessage> {
        // `/goal` 的说明与 Stop hook 的反馈之后不算 `getAttachments` 那一组（goal.md §8）。
        if !announce::inputs_due(history) {
            return Vec::new();
        }
        let has_tool = |name: &str| request.tool_names.iter().any(|tool| tool == name);
        let mut out = Vec::new();
        // 这一步的输入（context.md §4.4）：只在主线程的输入那一步有。
        let input = (thread == Thread::Main)
            .then(|| input_reminders::turn_input(history))
            .flatten();
        // 输入中间的 skill 提及（工作线 F82）：TUI 里键入的输入、有 Skill 工具时，排在最前面（提及那一组在
        // `environment` 之前，context.md §4.4）。
        if let Some(typed) = input.as_ref().and_then(input_reminders::typed)
            && self.config.surface == Surface::Interactive
            && has_tool(SKILL_TOOL)
            && !self.excludes(request, IncognitoKey::Skills)
        {
            let names = self
                .ports
                .listings
                .skill_mentions(request, typed)
                .await
                .unwrap_or_default();
            for name in names {
                let found = input_reminders::skill_mention(&name);
                out.push(self.attachment(input_reminders::SKILL_MENTION, found));
            }
        }
        let facts = self.facts(request).await;
        // 主工作目录是这个会话的当前目录：子代理的子会话在派生时取父会话当时的目录（F19，tools-files.md §3.3），
        // 与运行开始那一组（`subagent_start`）同一来源。
        let shown = self.shown_facts(request, facts.as_ref()).await;
        // Fork: incognito without `environment` announces neither the environment nor the model (Node env block).
        let environment = !self.excludes(request, IncognitoKey::Environment);
        if let Some(found) = shown.as_ref().filter(|_| environment).and_then(|shown| {
            environment::announce(history, shown, &self.config.additional_directories, desktop)
        }) {
            out.push(self.attachment(environment::SOURCE, found));
        }
        // 机器清单（R3，remote-exec.md §20.5.3）：紧跟环境段；只在有变化时发。
        if let Some(registry) = &self.machines {
            out.extend(
                machines::announce(history, &registry.machines(), &request.default_machine)
                    .map(|found| self.attachment(machines::SOURCE, found)),
            );
        }
        out.extend(
            announce::model(
                history,
                &request.selection,
                self.config.communication == CommunicationPrompt::Node,
            )
            .filter(|_| environment)
            .map(|found| self.attachment(announce::MODEL, found)),
        );
        // Fork (specs/fork-rust-reply-language.md): the Host's reply language, read on every collection of the main thread;
        // right after the model identity (Node: environment, model, output style, language). Not behind the environment
        // gate: Node's reader and announcement sit in the `main_turn` block.
        if thread == Thread::Main {
            let reading = self.read_reply_language(request).await;
            out.extend(
                // The whole log: the segment a compaction kept sits before the boundary and is part of what the model sees.
                language::announce(session, &reading).map(|found| {
                    self.attachment(rust_cli_kernel_api::reply_language::SOURCE, found)
                }),
            );
        }
        // `ultrathink`（工作线 F82）：生产者顺序在模型身份之后、延迟工具清单之前。
        out.extend(
            input
                .as_ref()
                .and_then(input_reminders::ultrathink)
                .map(|found| self.attachment(input_reminders::ULTRATHINK, found)),
        );
        out.extend(
            listings::deferred_for_request(history, &listings.deferred_tools, request)
                .map(|found| self.attachment(listings::DEFERRED_TOOLS, found)),
        );
        if has_tool(AGENT_TOOL) {
            out.extend(
                listings::agents(history, &listings.agents)
                    .map(|found| self.attachment(listings::AGENTS, found)),
            );
        }
        // MCP 服务器的 instructions（ext.md §3.6），在 agent 清单之后。
        out.extend(
            mcp::announce(history, mcp_instructions)
                .map(|found| self.attachment(mcp::SOURCE, found)),
        );
        // 读过的文件在磁盘上被改动（tools-files.md §4.1）：在 nested memory 之前；子代理查自己的记录。
        if let Some(changed) = &self.changed {
            for change in changed
                .changed_files(&request.session, &request.workspace)
                .await
            {
                out.push(self.attachment(changed::SOURCE, changed::render(&change)));
            }
        }
        // Fork: nested rules are project instructions too. Under the Node profile they ride the tool result that touched the
        // folder (`tool_result_reminder`), not an attachment.
        let nested = request.inject_agents_md
            && !self.excludes(request, IncognitoKey::ProjectInstructions)
            && self.config.instruction_lookup != InstructionLookup::Node;
        if let Some(facts) = facts.as_ref().filter(|_| nested) {
            let (files, _) = self.rule_files(request, facts, boundary).await;
            let scope = self.scope(request, facts);
            let seen = (
                &scope,
                &self.nested,
                &request.session,
                self.ports.shell.as_ref(),
            );
            let additional = self.config.additional_directories.as_slice();
            for found in nested::announce(seen, (facts, additional), history, &files).await {
                out.push(self.attachment(nested::SOURCE, found));
            }
        }
        if has_tool(SKILL_TOOL) {
            out.extend(
                listings::skills(session, &listings.skills)
                    .map(|found| self.attachment(listings::SKILLS, found)),
            );
        }
        // Fork: Node's post-edit diagnostics (specs/fork-rust-lsp.md "Event order"): after the skills listing, before
        // the plan-mode reminders, main thread only. Waits at most 2 s after the last mutation; a dropped request
        // leaves the pending edits for the next one.
        if thread == Thread::Main
            && let Some(code) = &self.code
            && let Some(body) = code.edit_diagnostics(&request.session).await
        {
            out.push(self.attachment(DIAGNOSTICS_SOURCE, (body, Value::Null)));
        }
        // 计划模式（工作线 L11c，context.md §13）：生产者顺序紧跟 skill_listing。
        out.extend(self.plan_mode(request, history).await);
        // bypass 模式的宣布（修复线 F43，shell-permissions.md §4.9）：生产者顺序在计划模式之后、静默提醒之前；
        // 子代理同样（不看 agentId）。
        out.extend(
            auto_mode::announce(history, request.mode, &request.tool_names)
                .map(|found| self.attachment(auto_mode::SOURCE, found)),
        );
        // 任务工具很久没用时的提醒（agents.md §7.4）：在 bypass 模式的宣布之后；子代理同样（读顶层会话的清单）。
        if has_tool(task_reminder::REQUIRED_TOOL)
            && let Some(tasks) = self.tasks.get()
            && task_reminder::due(history)
        {
            let listed = tasks.tasks(&request.session).await;
            out.push(self.attachment(task_reminder::SOURCE, task_reminder::render(&listed)));
        }
        // 静默提醒只给主线程。
        let silent_turns = thread == Thread::Main
            && models::shape(&request.selection.model)
                .is_some_and(|shape| shape.silent_turn_reminder);
        if let Some(found) = silent::announce(history, silent_turns) {
            out.push(self.attachment(silent::SOURCE, found));
        }
        if self.config.token_budget && announce::tokens_due(history) {
            let tokens = match thread {
                // 修 bug（F82）：以前只看边界之后的历史，压缩之后剩余 token 回到满额；计数应跨压缩延续（压缩前用掉的
                // 不归还），所以按全部历史从这次输入算起。
                Thread::Main => announce::tokens(session),
                Thread::Subagent(_) => announce::subagent_tokens(history),
            };
            out.push(self.attachment(announce::TOTAL_TOKENS, tokens));
        }
        // Fork (slice 5): a finished dream's reminder goes out once, on the next request of a main session (Node collects it at
        // every request of a turn and takes it then).
        if thread == Thread::Main
            && let Some(updates) = &self.memory_updates
            && let Some(update) = updates.take(&request.session)
        {
            out.push(self.attachment(
                MEMORY_UPDATE,
                (rust_cli_memory::format_memory_update(&update), Value::Null),
            ));
        }
        out
    }

    /// 每一步的上下文宣布，顺序是规则文件、会话上下文、日期，再是署名，在自动压缩之后。`history` 是最近一次
    /// 压缩边界之后的部分。
    ///
    /// 子代理同样每一步宣布（子循环与主循环是同一个循环）；Fork: a subagent with `injectAgentsMd: false` announces
    /// neither the rule files nor the session context.
    async fn announcements(
        &self,
        request: &ContextRequest,
        history: &[Message],
        boundary: Option<MessageId>,
    ) -> Vec<AttachmentMessage> {
        self.announce_group(request, history, boundary, false).await
    }

    /// The group a compaction with a kept tail puts before the summary (Node `buildCompactLeadingAnnouncements`,
    /// specs/fork-rust-compaction-context-order.md): `kept` is the kept tail and `boundary` the id the compaction commits.
    /// Rule files go as a full announcement and only when the tail has none (a change to an announced file stays a
    /// delta after the tail); the date by source, not by content: with any date in the tail, the next step adds the change.
    pub(crate) async fn leading_announcements(
        &self,
        request: &ContextRequest,
        kept: &[Message],
        boundary: MessageId,
    ) -> Vec<AttachmentMessage> {
        self.announce_group(request, kept, Some(boundary), true)
            .await
    }

    async fn announce_group(
        &self,
        request: &ContextRequest,
        history: &[Message],
        boundary: Option<MessageId>,
        leading: bool,
    ) -> Vec<AttachmentMessage> {
        let has_tool = |name: &str| request.tool_names.iter().any(|tool| tool == name);
        let child = request.agent.is_some() || matches!(request.source, QuerySource::Subagent(_));
        let mut out = Vec::new();
        let facts = self.facts(request).await;
        // Fork: a subagent with `injectAgentsMd: false` gets neither (rule 15 of the runtime-config spec).
        if let Some(facts) = facts.as_ref().filter(|_| request.inject_agents_md) {
            if !(leading && instructions::announced(history).is_some()) {
                let (files, reason) = self.rule_files(request, facts, boundary).await;
                let layout = instructions::Layout {
                    unreadable: &self.rules.unreadable(&request.session),
                    index_as_context: self
                        .memory(request)
                        .await
                        .and_then(|memory| memory.project().map(|project| project.index_as_context))
                        .unwrap_or(false),
                    js_trim: self.config.instruction_lookup == InstructionLookup::Node,
                };
                out.extend(
                    instructions::announce_with(history, &files, reason, layout)
                        .map(|found| self.attachment(instructions::SOURCE, found)),
                );
            }
            // `--system-prompt` 时 systemContext 为空：不发 git 状态（cli-args.md §4.2）。Fork: nor without `environment`.
            // Fork: on the desktop no subagent gets it (Node's child context has no project context, rule 15).
            if self.prompt_overrides(request).0.is_none()
                && !self.excludes(request, IncognitoKey::Environment)
                && (self.config.subagent_git_status || !child)
            {
                let git = self.ports.git.as_ref();
                out.extend(
                    session_context::announce(git, &request.workspace, facts, history)
                        .await
                        .map(|found| self.attachment(session_context::SOURCE, found)),
                );
            }
        }
        if !(leading
            && render::attachments(history, announce::DATE)
                .next()
                .is_some())
        {
            out.extend(
                announce::date(history, &self.ports.clock.today())
                    .map(|found| self.attachment(announce::DATE, found)),
            );
        }
        out.extend(
            announce::attribution(history, &self.config.attribution, has_tool(BASH_TOOL))
                // Node has no attribution reminder on any thread (no such source in core), so the desktop sends none.
                .filter(|_| self.config.communication != CommunicationPrompt::Node)
                .map(|found| self.attachment(announce::ATTRIBUTION, found)),
        );
        out
    }
}

#[async_trait]
impl ContextBuilder for PromptAssembler {
    async fn build(
        &self,
        request: ContextRequest,
        history: &[Message],
    ) -> Result<BuiltContext, OrchestrationError> {
        // 带历史的清单：条件 skill 的激活从历史推导（ext.md §2.6）。
        let listings = self
            .ports
            .listings
            .listings_for(&request, since_boundary(history))
            .await?;
        let worktree = crate::worktree_section(&request);
        let memory = self.memory(&request).await;
        let key_overrides = self.prompt_key_overrides(&request).await;
        let facts = PromptFacts {
            surface: self.config.surface,
            system_turns: crate::system::facts_system_turns(&request),
            tool_names: &request.tool_names,
            has_skills: !listings.skills.is_empty(),
            memory_dir: memory.as_ref().and_then(MemoryView::auto),
            project: memory
                .as_ref()
                .and_then(MemoryView::project)
                .map(project_memory::ProjectView::facts),
            node_tail: self.node_tail(&request),
            communication: system::Communication::of(self.config.communication, &key_overrides),
            output_style: self.output_style(&request),
            custom: self.prompt_overrides(&request).0,
            append: self.prompt_overrides(&request).1,
            token_budget: self.config.token_budget,
            incognito: self.incognito.get(&request.session),
            worktree: worktree.as_deref(),
        };
        let system = system_blocks(&facts);
        // 当步的 attachment 在 `start_attachments` / `turn_attachments`（query.md §1.1；子代理同样，F16）；摘要请求见
        // `auxiliary.rs`（context.md §4.1）。
        let attachments = if Thread::of(&request.source).is_some() {
            let boundary = last_boundary(history);
            let window = since_boundary(history);
            self.announcements(&request, window, boundary).await
        } else if request.source == QuerySource::Compact {
            self.auxiliary_announcements(&request, history).await
        } else {
            // 旁路请求没有宣布。
            Vec::new()
        };
        Ok(BuiltContext {
            system,
            attachments,
        })
    }

    /// Fork (slice 3 layer B): the model identity for the request's model, after the user took an off-peak run over.
    /// The same comparison and the same incognito gate as the per-step group (`turn_group`).
    async fn model_announcement(
        &self,
        request: ContextRequest,
        history: &[Message],
    ) -> Result<Option<AttachmentMessage>, OrchestrationError> {
        if Thread::of(&request.source).is_none()
            || self.excludes(&request, IncognitoKey::Environment)
        {
            return Ok(None);
        }
        Ok(announce::model(
            history,
            &request.selection,
            self.config.communication == CommunicationPrompt::Node,
        )
        .map(|found| self.attachment(announce::MODEL, found)))
    }

    /// 当步的 attachment（query.md §1.1）：主线程与子代理的工具轮结束时（子代理见 agents.md
    /// §4.3）；摘要与旁路请求没有。
    async fn turn_attachments(
        &self,
        request: ContextRequest,
        history: &[Message],
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        let Some(thread) = Thread::of(&request.source) else {
            return Ok(Vec::new());
        };
        let window = since_boundary(history);
        let listings = self.ports.listings.listings_for(&request, window).await?;
        let mcp = self.ports.listings.mcp_instructions(&request).await?;
        let boundary = last_boundary(history);
        let windows = (history, window);
        // Fork: the ZCode Desktop Context rides the environment announcement; creating the Gen UI directory can fail
        // the request, as it did when the text was a system section.
        let desktop = self.desktop_facts(&request).await?;
        Ok(self
            .turn_group(
                (&request, thread),
                windows,
                boundary,
                (&listings, &mcp),
                desktop.as_ref(),
            )
            .await)
    }

    /// 一次运行开始时的当步 attachment：主线程同 `turn_attachments`（人类输入之后）；子代理是进入
    /// 子循环前的那一组（修复线 F16，agents.md §4.3）。
    ///
    /// 修 bug（F16）：以前子代理在每一步的 `build` 里给出全部 attachment，工具轮之后没有 agent
    /// 清单与剩余 token，计划模式提醒提前到第一个请求。
    /// Fork (slice 5): a batch that held a finished dream's `memory_update` could not be stored, so the update is put back for
    /// the next request (Node's catch around `persistAnnouncements`).
    fn attachments_unsaved(
        &self,
        session: &rust_cli_kernel_api::ids::SessionId,
        attachments: &[AttachmentMessage],
    ) {
        if attachments
            .iter()
            .any(|attachment| attachment.source == MEMORY_UPDATE)
            && let Some(updates) = &self.memory_updates
        {
            updates.give_back(session);
        }
    }

    /// Fork (specs/fork-rust-nested-agents-md.md): the nested AGENTS.md reminder of a call, as Node appends it to the
    /// tool result. Only under the Node instruction profile (the desktop app-server); the other surfaces get
    /// `nested_memory` attachments.
    async fn tool_result_reminder(
        &self,
        call: NestedCall<'_>,
        history: &[Message],
        reservation: &mut NestedReservation,
    ) -> Option<String> {
        // No I/O at all for a call that cannot trigger discovery (an MCP, Agent or WebFetch call): Node resolves the
        // touched paths first and stops when there are none.
        if self.config.instruction_lookup != InstructionLookup::Node
            || !nested_node::triggers(call.tool)
            || self
                .incognito
                .excludes(call.session, IncognitoKey::ProjectInstructions)
        {
            return None;
        }
        let facts = match self.ports.info.facts(call.workspace).await {
            Ok(facts) => facts,
            Err(error) => {
                tracing::debug!(event = "instructions.nested.skipped", %error, "environment facts unavailable");
                return None;
            }
        };
        let live = rust_cli_kernel_api::env_shell::current_dir(
            self.ports.shell.as_ref(),
            call.workspace,
            call.session,
        )
        .await;
        // The startup sources the model was told, which discovery never delivers again (Node `rootSourcePaths`). A
        // session that was never announced the instruction files (a subagent without `injectAgentsMd`) has none.
        let sources: Vec<String> = self
            .rules
            .current(call.session)
            .map(|files| files.iter().map(|file| file.path.clone()).collect())
            .unwrap_or_default();
        let env = nested_node::Env {
            files: self.ports.files.as_ref(),
            workspace: call.workspace,
            session: call.session,
            paths: nested_node_paths::Paths::new(&facts.platform),
            live_cwd: live.as_str(),
            root_sources: &sources,
            misses: &self.nested_misses,
            now_ms: self.ports.clock.now_ms(),
        };
        // What the model sees, not only the window after the boundary: the boundary's preserved segment comes back.
        let active = rust_cli_kernel_api::history::active(history);
        let visible: Vec<&Message> = active.iter().map(AsRef::as_ref).collect();
        env.reminder(&call, &visible, reservation).await
    }

    async fn start_attachments(
        &self,
        request: ContextRequest,
        history: &[Message],
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        if !matches!(request.source, QuerySource::Subagent(_)) {
            return self.turn_attachments(request, history).await;
        }
        let window = since_boundary(history);
        let listings = self.ports.listings.listings_for(&request, window).await?;
        Ok(self
            .subagent_start(&request, (history, window), &listings)
            .await)
    }
}

/// 测试用：主循环运行开始那一步看到的全部 attachment，按落库顺序（运行开始的当步 attachment 在前，再是 `build`
/// 的上下文宣布，中间没有 UserPromptSubmit 的结果；query.md §1.1）。
#[cfg(test)]
impl PromptAssembler {
    pub(crate) async fn step(
        &self,
        request: ContextRequest,
        history: &[Message],
    ) -> Result<BuiltContext, OrchestrationError> {
        let mut attachments = self.start_attachments(request.clone(), history).await?;
        let mut seen: Vec<Message> = history.to_vec();
        seen.extend(attachments.iter().cloned().map(Message::Attachment));
        let mut built = self.build(request, &seen).await?;
        attachments.append(&mut built.attachments);
        built.attachments = attachments;
        Ok(built)
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "leading_tests.rs"]
mod leading_tests;

#[cfg(test)]
#[path = "rules_flow_tests.rs"]
mod rules_flow_tests;

#[cfg(test)]
#[path = "rules_lookup_tests.rs"]
mod rules_lookup_tests;

#[cfg(test)]
#[path = "rules_lookup_edge_tests.rs"]
mod rules_lookup_edge_tests;

#[cfg(test)]
#[path = "rules_sources_tests.rs"]
mod rules_sources_tests;

#[cfg(test)]
#[path = "automem_tests.rs"]
mod automem_tests;

#[cfg(test)]
#[path = "project_memory_tests.rs"]
mod project_memory_tests;

#[cfg(test)]
#[path = "auxiliary_tests.rs"]
mod auxiliary_tests;

#[cfg(test)]
#[path = "post_compact_tests.rs"]
mod post_compact_tests;

#[cfg(test)]
#[path = "nested_node_assembler_tests.rs"]
mod nested_node_assembler_tests;

#[cfg(test)]
#[path = "instructions_trim_tests.rs"]
mod instructions_trim_tests;
