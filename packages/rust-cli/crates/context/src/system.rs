//! system prompt 段落与分块、缓存断点。
//!
//! 第一方形状分三块（billing 头不发送，见 context.md §7）：
//! 1. 身份句，无 cache_control；
//! 2. 静态段（lean body），`cache_control {ephemeral, scope: global}`；
//! 3. 会话段，各段用空行连接，`cache_control {ephemeral}`。
//!
//! 只实现 lean 变体：当前模型族都走 lean，非 lean 的完整段落
//! （intro / system / doing tasks / actions / tools / tone）未覆盖，登记在 context.md §8。

use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_kernel_api::model::{CacheControl, SystemBlock};
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_prompts::models;
use rust_cli_prompts::texts::{self, render};

use crate::analysis::PromptSection;
use crate::config::{CommunicationPrompt, OutputStyle, Surface};
use crate::render::{Bullet, bullets};
use crate::system_keys::{Identity, KeyOverrides, cli_prefix, usable};
use rust_cli_kernel_api::prompt_overrides::SystemPromptOverrides;
use rust_cli_kernel_api::tool_names;

/// Fork: the worktree section's name in `/context` (Node `buildExecutionWorktreeSection`).
pub(crate) const WORKTREE_NAME: &str = "Execution Worktree";

/// 提示词里提到的工具名。
pub(crate) const SKILL_TOOL: &str = tool_names::SKILL;
pub(crate) const AGENT_TOOL: &str = tool_names::AGENT;
pub(crate) const BASH_TOOL: &str = tool_names::BASH;

/// `<total_tokens>` 的预算（padded-countdown 模式的默认值）。
pub(crate) const TOTAL_TOKENS_BUDGET: u64 = 15_000_000;

/// 组装 system prompt 所需的事实。
pub(crate) struct PromptFacts<'a> {
    pub surface: Surface,
    /// 模型接受对话中间的 system 消息（生效配置，答不出时按卡片回退：[`facts_system_turns`]，model.md §11）。
    pub system_turns: bool,
    pub tool_names: &'a [String],
    /// 这一步有可宣布的 skill。
    pub has_skills: bool,
    pub memory_dir: Option<&'a str>,
    /// Fork (specs/fork-rust-project-memory.md, slice 2): the desktop app-server's project memory of this session. Never set
    /// together with `memory_dir`.
    pub project: Option<ProjectFacts<'a>>,
    /// Fork: the desktop app-server's main request with the default prompt gets Node's `# Finishing work` and
    /// `# Memory, notes and feedback` sections whatever the memory gate says (core `context/builder.ts`).
    pub node_tail: bool,
    /// Fork: the Communication part of the default prompt (specs/fork-rust-communication-prompt.md).
    pub communication: Communication<'a>,
    pub output_style: Option<&'a OutputStyle>,
    /// `--system-prompt` 的文字（cli-args.md §4）：有它时缺省段落不出现。
    pub custom: Option<&'a str>,
    /// `--append-system-prompt` 的文字。
    pub append: Option<&'a str>,
    /// Fork: [`crate::ContextConfig::token_budget`].
    pub token_budget: bool,
    /// Fork: the session's incognito profile (specs/fork-rust-agent-parity.md, "Incognito sessions"). None renders
    /// the normal prompt unchanged.
    pub incognito: Option<IncognitoProfile>,
    /// Fork: Node's execution worktree section (`# Environment` and the sentence), already rendered
    /// (specs/fork-rust-execution-worktree-context.md). Not gated by incognito.
    pub worktree: Option<&'a str>,
}

/// Fork: the Communication part of a default prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Communication<'a> {
    /// The three short sections `Communication`, `Pronouns` and `Caution`.
    Lean,
    /// Node's one section: the user's override, or Node's default text. Both paragraphs the short sections carry are inside
    /// Node's text, so neither of them is sent again. `keys` are the other four overrides of the desktop's system prompt
    /// (specs/fork-rust-system-prompt-keys.md); the first block, the identity (static) block and context management are
    /// Node's parts too.
    Node {
        text: Option<&'a str>,
        keys: KeyOverrides<'a>,
    },
}

impl<'a> Communication<'a> {
    /// `overrides` are what this request may render (empty for a request that gets the defaults).
    pub(crate) fn of(choice: CommunicationPrompt, overrides: &'a SystemPromptOverrides) -> Self {
        match choice {
            CommunicationPrompt::Lean => Self::Lean,
            CommunicationPrompt::Node => Self::Node {
                text: overrides.communication.as_deref(),
                keys: KeyOverrides {
                    cli_prefix: overrides.cli_prefix.as_deref(),
                    identity_intro: overrides.identity_intro.as_deref(),
                    harness: overrides.harness.as_deref(),
                    context_management: overrides.context_management.as_deref(),
                },
            },
        }
    }

    /// The first system block: the lean identity sentence, or Node's cli prefix with its override.
    fn first_block(self) -> &'a str {
        match self {
            Self::Lean => texts::identity(),
            Self::Node { keys, .. } => cli_prefix(&keys),
        }
    }

    /// The desktop's static block, None for the lean text.
    fn identity(self, facts: &PromptFacts<'_>) -> Option<Identity<'a>> {
        match self {
            Self::Lean => None,
            Self::Node { keys, .. } => Some(Identity::new(
                keys,
                facts.output_style.is_some(),
                facts.system_turns,
                facts.incognito.as_ref(),
            )),
        }
    }
}

/// Fork: what the `# Memory` section of a project memory session is rendered from.
#[derive(Clone, Copy)]
pub(crate) struct ProjectFacts<'a> {
    /// The memory root, without a trailing separator (Node writes `{{memoryRoot}}/`).
    pub root: &'a str,
    /// The `memory-guidance` override; it owns the whole body.
    pub guidance: Option<&'a str>,
}

fn cache(scope: Option<&str>) -> Option<CacheControl> {
    Some(CacheControl {
        kind: "ephemeral".to_owned(),
        ttl: None,
        scope: scope.map(str::to_owned),
    })
}

/// 这一步模型是否接受对话中间的 system 消息：请求带的生效配置（修复线 F23），答不出时按卡片（model.md §11）。
/// 与 query 的 normalize 同一个判定，提醒的措辞与消息的形状不会不一致。
pub(crate) fn facts_system_turns(request: &ContextRequest) -> bool {
    models::mid_conversation_system(
        &request.selection.model,
        request
            .capabilities
            .map(|found| found.supports_mid_conversation_system),
    )
}

/// 模型支持对话中间的 system 消息时说 system turn，否则说 `<system-reminder>` 标签
/// （lean 变体）。
fn reminders(system_turns: bool) -> &'static str {
    if system_turns {
        texts::reminders_system_turns()
    } else {
        texts::reminders_tags()
    }
}

/// 静态段：所有会话共用、可跨会话缓存（`scope: global`）。
fn lean_body(facts: &PromptFacts<'_>) -> String {
    // Fork: the desktop sends Node's identity section (specs/fork-rust-system-prompt-keys.md K7).
    if let Some(identity) = facts.communication.identity(facts) {
        return identity.render();
    }
    let intro = if facts.output_style.is_some() {
        texts::intro_output_style()
    } else {
        texts::intro()
    };
    let body = render(
        texts::lean_body(),
        &[
            ("intro", intro),
            ("security", texts::security()),
            ("reminders", reminders(facts.system_turns)),
        ],
    );
    match &facts.incognito {
        None => body,
        Some(profile) => incognito_body(profile, intro, &body),
    }
}

/// Fork: the static section of an incognito session. `identity` owns the intro sentence and `harness` the
/// `# Harness` block; the security notice is never toggled (Node `buildIdentitySection`).
fn incognito_body(profile: &IncognitoProfile, intro: &str, body: &str) -> String {
    let harness = body.find(HARNESS_HEADING).map(|at| &body[at..]);
    let mut parts = Vec::new();
    if profile.identity {
        parts.push(intro);
    }
    parts.push(texts::security());
    if profile.harness {
        parts.extend(harness);
    }
    parts.join("\n\n")
}

/// Fork: the heading that starts the harness part of the static section (`prompts/system/lean_body.txt`).
const HARNESS_HEADING: &str = "# Harness";

/// `# Session-specific guidance`（lean 时不提 Agent 工具的用法）。
fn guidance(facts: &PromptFacts<'_>) -> Option<String> {
    let mut lines = Vec::new();
    if facts.surface == Surface::Interactive {
        lines.push(Bullet::Line(texts::guidance_shell().to_owned()));
    }
    if facts.has_skills && facts.tool_names.iter().any(|name| name == SKILL_TOOL) {
        lines.push(Bullet::Line(texts::guidance_skills().to_owned()));
    }
    if lines.is_empty() {
        return None;
    }
    Some(render(texts::guidance(), &[("lines", &bullets(lines))]))
}

/// 会话段：按固定的顺序，空段跳过。每段带 `/context` 明细里的名字（context-usage.md §3.1）。
fn session_sections(facts: &PromptFacts<'_>) -> Vec<PromptSection> {
    let section = PromptSection::new;
    // Fork: incognito without `harness` drops the dynamic behavior (Communication, Pronouns) and the session
    // guidance; Caution, the confirm-first paragraph, stays as the safety floor (Node `DEFAULT_CONFIRMATION_PARAGRAPH`).
    let harness = facts.incognito.is_none_or(|profile| profile.harness);
    let mut sections = Vec::new();
    match facts.communication {
        Communication::Lean => {
            if harness {
                sections.push(section(
                    "Communication",
                    texts::communication_lean().to_owned(),
                ));
                sections.push(section("Pronouns", texts::pronouns().to_owned()));
            }
            sections.push(section("Caution", texts::action_caution().to_owned()));
        }
        // Node's text carries the pronoun and confirm-first paragraphs itself. A session without `harness` has no section:
        // the confirm-first paragraph is the last paragraph of the identity (static) block there, as in Node
        // (specs/fork-rust-system-prompt-keys.md K5).
        Communication::Node { text, .. } => {
            if harness {
                sections.push(section(
                    "Communication",
                    text.unwrap_or_else(|| texts::communication()).to_owned(),
                ));
            }
        }
    }
    if harness {
        sections.extend(guidance(facts).map(|text| section("Session guidance", text)));
    }
    if let Some(dir) = facts.memory_dir {
        sections.push(section(
            "Memory",
            render(texts::memory_lean(), &[("memory_dir", dir)]),
        ));
    }
    if let Some(project) = facts.project {
        // Node `buildMemorySection`: the override, else the default text, with `{{memoryRoot}}` substituted by the one
        // `\w+` pass of `renderSystemPromptTemplate`.
        let body = match project.guidance {
            Some(text) => text,
            None => texts::project_memory_guidance(),
        };
        sections.push(section(
            "Memory",
            texts::render_words(body, &[("memoryRoot", project.root)]),
        ));
    }
    // Fork: Node puts the worktree notice after Memory and before Context management; it is isolation context, so no
    // incognito toggle drops it. With `--system-prompt` the caller sends it on its own instead ([`custom_sections`]).
    if facts.custom.is_none() {
        sections.extend(
            facts
                .worktree
                .map(|text| section(WORKTREE_NAME, text.to_owned())),
        );
    }
    // 没有环境段（修复线 F51，context.md §6）。`/context` 的计数用同一个列表。
    // Fork: a `context-management` override owns the whole body, the act-don't-rederive paragraph included
    // (specs/fork-rust-system-prompt-keys.md K9).
    let context_override = match facts.communication {
        Communication::Node { keys, .. } => usable(keys.context_management),
        Communication::Lean => None,
    };
    match context_override {
        Some(text) => sections.push(section("Context management", text.to_owned())),
        None => {
            sections.push(section(
                "Context management",
                texts::context_management().to_owned(),
            ));
            sections.push(section(
                "Working style",
                texts::act_dont_rederive().to_owned(),
            ));
        }
    }
    // Fork: Node's `# Finishing work` and `# Memory, notes and feedback` follow Context management for every main session
    // with the default prompt, with or without a memory directory (core `context/builder.ts`, `dynamic-sections.ts`).
    if facts.node_tail {
        sections.push(section(
            "Finishing work",
            texts::finishing_work().to_owned(),
        ));
        sections.push(section(
            "Memory notes",
            texts::project_memory_notes().to_owned(),
        ));
    }
    if facts.token_budget {
        sections.push(section("Token budget", total_tokens(TOTAL_TOKENS_BUDGET)));
    }
    sections
}

pub(crate) fn total_tokens(left: u64) -> String {
    render(texts::total_tokens(), &[("tokens", &left.to_string())])
}

/// `/context` 计数用的段落（分析用的段落列表，context-usage.md §3）：静态段一段，加会话段的各段；
/// 拼起来与 [`system_blocks`] 的后两块相同，不含身份句。给了 `--system-prompt` 时是它，`--append-system-prompt`
/// 是最后一段。每段带名字（§3.1）。
pub(crate) fn sections(facts: &PromptFacts<'_>) -> Vec<PromptSection> {
    let mut sections = match facts.custom {
        Some(custom) => vec![PromptSection::new("Custom prompt", custom.to_owned())],
        None => {
            let mut sections = vec![PromptSection::new("Core instructions", lean_body(facts))];
            sections.extend(session_sections(facts));
            sections
        }
    };
    sections.extend(appended(facts));
    // Fork: with `--system-prompt` the worktree notice is the trailing block ([`system_blocks`]); otherwise it is a
    // session section above.
    if facts.custom.is_some() {
        sections.extend(
            facts
                .worktree
                .map(|text| PromptSection::new(WORKTREE_NAME, text.to_owned())),
        );
    }
    sections
}

fn appended(facts: &PromptFacts<'_>) -> Option<PromptSection> {
    facts
        .append
        .map(|text| PromptSection::new("Appended prompt", text.to_owned()))
}

/// system 段（cli-args.md §4.2，段落的数组分块）：
/// - 缺省：身份句（无 cache_control）、静态段（`scope: global`）、会话段；`--append-system-prompt` 是会话段的最后一段；
/// - `--system-prompt`：身份句与一块“自定义文字 + 追加文字”，两块都是 `{ephemeral}`（没有动态边界，不分静态段）。
pub(crate) fn system_blocks(facts: &PromptFacts<'_>) -> Vec<SystemBlock> {
    if let Some(custom) = facts.custom {
        let text = std::iter::once(custom)
            .chain(facts.append)
            .collect::<Vec<_>>()
            .join("\n\n");
        // Fork: incognito without `identity` drops the identity block here too (Node `identityOff` precedes the
        // custom prompt).
        let identity = facts
            .incognito
            .is_none_or(|profile| profile.identity)
            .then(|| SystemBlock {
                text: facts.communication.first_block().to_owned(),
                cache_control: cache(None),
            });
        // Fork: Node sends the worktree notice as its own dynamic system message after the custom text.
        let worktree = facts.worktree.map(|text| SystemBlock {
            text: text.to_owned(),
            cache_control: cache(None),
        });
        return identity
            .into_iter()
            .chain([SystemBlock {
                text,
                cache_control: cache(None),
            }])
            .chain(worktree)
            .collect();
    }
    let session: Vec<String> = session_sections(facts)
        .into_iter()
        .chain(appended(facts))
        .map(|section| section.text)
        .collect();
    // Fork: incognito without `identity` sends no identity block (never an empty block).
    let identity = facts.incognito.is_none_or(|profile| profile.identity);
    let mut blocks = Vec::with_capacity(3);
    if identity {
        blocks.push(SystemBlock {
            text: facts.communication.first_block().to_owned(),
            cache_control: None,
        });
    }
    blocks.extend([
        stable_block(facts),
        SystemBlock {
            text: session.join("\n\n"),
            cache_control: cache(None),
        },
    ]);
    blocks
}

/// The static block: the same for every session, so it is cacheable across sessions (`scope: global`). Fork: Node's
/// ZCode Desktop Context is not part of it any more; it rides the environment announcement
/// (specs/fork-rust-desktop-context-announcement.md). Fork: a desktop session whose block renders an `identity-intro` or
/// `harness` override is specific to the session, so its block has no scope (Node never marks one;
/// specs/fork-rust-system-prompt-keys.md K8).
fn stable_block(facts: &PromptFacts<'_>) -> SystemBlock {
    let per_session = facts
        .communication
        .identity(facts)
        .is_some_and(|identity| identity.is_per_session());
    SystemBlock {
        text: lean_body(facts),
        cache_control: cache((!per_session).then_some("global")),
    }
}

#[cfg(test)]
#[path = "system_tests.rs"]
mod tests;
