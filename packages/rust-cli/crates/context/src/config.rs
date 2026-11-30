//! 上下文组装的配置（docs/specs/rust-cli/context.md §2）。
//!
//! 由入口 crate 按进程形态与设置构造，经 runtime 传给 [`crate::PromptAssembler`]；不读进程环境。

use rust_cli_kernel_api::env::EnvPath;

/// 前端形态：`-p`（非交互）与 TUI 的提示词有差别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// `-p` / stream-json。
    Print,
    /// 终端界面。
    Interactive,
}

/// 输出风格（设置 `outputStyle`）。设置了输出风格时，身份后的第一句换成按风格回答的说法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputStyle {
    pub name: String,
    pub keep_coding_instructions: bool,
}

/// commit 与 PR 的署名行（attribution 设置）。为空的一行不提。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    pub commit: Option<String>,
    pub pr: Option<String>,
}

impl Default for Attribution {
    /// ZCode 的署名（用户决定，见 context.md §4.6）。
    fn default() -> Self {
        Self {
            commit: Some(rust_cli_prompts::texts::attribution_commit_value().to_owned()),
            pr: Some(rust_cli_prompts::texts::attribution_pr_value().to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextConfig {
    pub surface: Surface,
    /// 自动记忆目录（展示给模型的路径文本）；None 表示自动记忆关闭，不渲染记忆段。
    /// 目录由 `StoragePaths::memory_dir` 解析，并由记忆能力保证已经存在（提示词说它已存在）。
    pub memory_dir: Option<String>,
    pub output_style: Option<OutputStyle>,
    pub attribution: Attribution,
    /// `--system-prompt`（docs/specs/rust-cli/cli-args.md §4）：替换缺省的 system prompt 段落；这时也不发 git 状态
    /// （systemContext 为空），规则文件与日期照常。
    pub custom_system_prompt: Option<String>,
    /// `--append-system-prompt`：接在 system prompt 最后一段之后（空行连接）。
    pub append_system_prompt: Option<String>,
    /// `--add-dir`（cli-args.md §6）：主 env 上解析过的附加工作目录，环境段与嵌套规则文件的范围。它是会话的选择，
    /// 不是执行环境的事实，所以由会话配置持有（deployment.md §21）；权限规则另外持有同一份。
    pub additional_directories: Vec<EnvPath>,
    /// Fork: the `<total_tokens>` budget (the system prompt's "Token budget" section and the per-step reminder). Node
    /// sends both on every surface, the desktop included (`context/builder.ts` `buildTotalTokensSection`,
    /// `runtime/methods/turn-loop.ts` `appendTotalTokensReminder`); no surface turns it off.
    pub token_budget: bool,
    /// Fork: Node's "ZCode Desktop Context" text, sent with the environment announcement. Some only for the app-server started with
    /// `--surface desktop` (the Host's rollout decision, specs/fork-rust-agent-parity.md); None everywhere else.
    pub desktop: Option<DesktopContext>,
    /// Fork: whether a subagent gets the git status. The app-server turns it off: Node's child context builder
    /// (core `runtime/methods/context.ts`, `createSubagentContextBuilder`) has no project context
    /// (specs/fork-rust-subagent-runtime-config.md rule 15).
    pub subagent_git_status: bool,
    /// Fork: which Project instruction files load (specs/fork-rust-agent-parity.md, "Project instruction file lookup on the
    /// desktop app-server"). The one owner of the choice; every consumer of the loaded set reads it through `Scope`.
    pub instruction_lookup: InstructionLookup,
    /// Fork: which Communication text a default system prompt carries (specs/fork-rust-communication-prompt.md). The one
    /// owner of the choice.
    pub communication: CommunicationPrompt,
}

/// Fork: the text of the Communication part of the system prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CommunicationPrompt {
    /// The short zcode-rs sections (`Communication`, `Pronouns`, `Caution`): the TUI and `-p`.
    #[default]
    Lean,
    /// Node's `DEFAULT_COMMUNICATION_PROMPT` in one section, or the user's `communication` override in its place (the desktop
    /// app-server).
    Node,
}

/// Fork: how the loader picks Project instruction files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstructionLookup {
    /// Every ancestor's files up to the filesystem root (the TUI and `-p`).
    #[default]
    AllAncestors,
    /// Node's rule (the desktop app-server): the nearest `AGENTS.md` only, nothing above the nearest git root.
    Node,
}

/// Fork: the facts behind Node's "ZCode Desktop Context" text (core `context/sections/desktop.ts`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopContext {
    /// The Host's Gen UI output root (`ZCODE_GEN_UI_OUTPUT_ROOT`). None: the section says inline Gen UI is unavailable.
    pub gen_ui_root: Option<String>,
}

impl ContextConfig {
    pub fn new(surface: Surface) -> Self {
        Self {
            surface,
            memory_dir: None,
            output_style: None,
            attribution: Attribution::default(),
            custom_system_prompt: None,
            append_system_prompt: None,
            additional_directories: Vec::new(),
            token_budget: true,
            desktop: None,
            subagent_git_status: true,
            instruction_lookup: InstructionLookup::AllAncestors,
            communication: CommunicationPrompt::Lean,
        }
    }
}
