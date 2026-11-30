//! system prompt 段落与上下文 reminder 的文本（docs/specs/rust-cli/context.md §6）。
//!
//! 每个函数对应 `packages/rust-cli/prompts/` 下的一个 `.txt` 文件：一部分由
//! `scripts/rust-cli/prompts/system.mjs` 生成并 `--check`，其余手工维护。
//! 模板变量写成 `{{name}}`，用 [`render`] 填入。

use rust_cli_base::include_lf;

use crate::trim;

macro_rules! texts {
    ($($name:ident => $path:literal,)*) => {
        $(
            #[doc = concat!("`prompts/", $path, ".txt`")]
            pub fn $name() -> &'static str {
                trim(include_lf!(concat!("../../../prompts/", $path, ".txt")))
            }
        )*

        #[cfg(test)]
        pub(crate) const ALL: &[(&str, fn() -> &'static str)] = &[$(($path, $name)),*];
    };
}

texts! {
    identity => "system/identity",
    lean_body => "system/lean_body",
    intro => "system/intro",
    intro_output_style => "system/intro_output_style",
    security => "system/security",
    reminders_system_turns => "system/reminders_system_turns",
    reminders_tags => "system/reminders_tags",
    communication_lean => "system/communication_lean",
    // Fork (specs/fork-rust-communication-prompt.md): Node's `DEFAULT_COMMUNICATION_PROMPT`, written by
    // `scripts/rust-cli/communication-prompt-goldens.ts`. The desktop app-server sends it instead of the three short sections
    // `communication_lean`, `pronouns` and `action_caution`.
    communication => "system/communication",
    // The last paragraph of that text, Node's `DEFAULT_CONFIRMATION_PARAGRAPH`: the floor of a desktop session without `harness`.
    communication_confirmation => "system/communication_confirmation",
    pronouns => "system/pronouns",
    action_caution => "system/action_caution",
    guidance => "system/guidance",
    guidance_shell => "system/guidance_shell",
    guidance_skills => "system/guidance_skills",
    memory_lean => "system/memory_lean",
    context_management => "system/context_management",
    act_dont_rederive => "system/act_dont_rederive",
    // Fork: Node's workflow subagent identity (core `context/sections/workflow-actor.ts`), the opening sentence and the
    // contract; `workflow_actor` builds the section from these, the security notice and the harness block.
    workflow_actor_opening => "system/workflow_actor_opening",
    workflow_actor_contract => "system/workflow_actor_contract",
    workflow_actor_harness => "system/harness_block",
    // Fork (specs/fork-rust-system-prompt-keys.md): Node's defaults of `cli-prefix`, `identity-intro` and the Output Style
    // intro, and the `# Harness` block for a model without mid-conversation system turns, written by
    // `scripts/rust-cli/system-prompt-keys-goldens.ts`. The desktop app-server sends them instead of the lean `identity`,
    // `intro`, `intro_output_style` and `lean_body` texts; `workflow_actor_harness` is the block for a model with them.
    cli_prefix => "system/cli_prefix",
    identity_intro => "system/identity_intro",
    identity_intro_output_style => "system/identity_intro_output_style",
    harness_block_reminders => "system/harness_block_reminders",
    // Fork: Node's "ZCode Desktop Context" section (core `context/sections/desktop.ts`), byte for byte.
    desktop_context => "system/desktop_context",
    desktop_gen_ui => "system/desktop_gen_ui",
    desktop_no_longer => "context/desktop_no_longer",
    total_tokens => "context/total_tokens",
    environment => "context/environment",
    environment_cwd => "context/environment_cwd",
    environment_cwd_was => "context/environment_cwd_was",
    environment_git => "context/environment_git",
    environment_git_was => "context/environment_git_was",
    environment_additional => "context/environment_additional",
    environment_additional_added => "context/environment_additional_added",
    environment_additional_removed => "context/environment_additional_removed",
    environment_platform => "context/environment_platform",
    environment_shell => "context/environment_shell",
    environment_os => "context/environment_os",
    environment_untrusted => "context/environment_untrusted",
    environment_visualization => "context/environment_visualization",
    environment_visualization_was => "context/environment_visualization_was",
    environment_update => "context/environment_update",
    // Fork: the execution worktree notice (core `context/sections/env-info.ts`).
    execution_worktree => "context/execution_worktree",
    execution_worktree_branch => "context/execution_worktree_branch",
    execution_worktree_missing => "context/execution_worktree_missing",
    execution_worktree_section => "context/execution_worktree_section",
    execution_worktree_subagent => "context/execution_worktree_subagent",
    model => "context/model",
    model_unnamed => "context/model_unnamed",
    model_cutoff => "context/model_cutoff",
    deferred_tools => "context/deferred_tools",
    deferred_tools_local => "context/deferred_tools_local",
    deferred_tools_removed => "context/deferred_tools_removed",
    deferred_tools_pending => "context/deferred_tools_pending",
    deferred_tools_removed_mcp => "context/deferred_tools_removed_mcp",
    deferred_tools_removed_mcp_many => "context/deferred_tools_removed_mcp_many",
    deferred_tools_readded_mcp => "context/deferred_tools_readded_mcp",
    deferred_tools_readded => "context/deferred_tools_readded",
    ultrathink_effort => "context/ultrathink_effort",
    skill_mention => "context/skill_mention",
    agents => "context/agents",
    agents_new => "context/agents_new",
    agents_removed => "context/agents_removed",
    ambient => "context/ambient",
    agents_concurrency => "context/agents_concurrency",
    skills => "context/skills",
    mcp_instructions => "context/mcp_instructions",
    mcp_instructions_removed => "context/mcp_instructions_removed",
    date => "context/date",
    date_changed => "context/date_changed",
    silent_turn => "context/silent_turn",
    attribution => "context/attribution",
    attribution_commit => "context/attribution_commit",
    attribution_pr => "context/attribution_pr",
    attribution_commit_value => "context/attribution_commit_value",
    attribution_pr_value => "context/attribution_pr_value",
    attribution_none => "context/attribution_none",
    instructions => "context/instructions",
    instructions_file => "context/instructions_file",
    instructions_project => "context/instructions_project",
    instructions_local => "context/instructions_local",
    instructions_automem => "context/instructions_automem",
    instructions_user => "context/instructions_user",
    instructions_managed => "context/instructions_managed",
    instructions_changed => "context/instructions_changed",
    instructions_reread => "context/instructions_reread",
    instructions_reread_only => "context/instructions_reread_only",
    instructions_removed => "context/instructions_removed",
    // Fork (specs/fork-rust-project-memory.md, slice 2): Node's project memory texts. `project_memory_guidance` and
    // `project_memory_notes` are written by `scripts/rust-cli/project-memory-prompt-goldens.ts` from the Node constants;
    // `crates/context` checks the rendered output against Node's.
    project_memory_guidance => "system/project_memory_guidance",
    project_memory_notes => "system/project_memory_notes",
    // Slice 4: Node's extraction prompt body and its existing-memories block (`{{manifest}}` is the list), written by
    // `scripts/rust-cli/project-memory-extraction-goldens.ts` from `DEFAULT_MEMORY_EXTRACTION_PROMPT`.
    project_memory_extraction => "system/project_memory_extraction",
    project_memory_extraction_existing => "system/project_memory_extraction_existing",
    // Slice 5: the manual `/dream`. The default body, the fixed tail (`{{count}}`, `{{sessions}}`), the command's replies and the
    // two fixed lines of the `memory_update` reminder, all written by `scripts/rust-cli/project-memory-dream-goldens.ts` from
    // Node's code (the dashes in them are Node's own).
    project_memory_dream => "system/project_memory_dream",
    project_memory_dream_tail => "system/project_memory_dream_tail",
    project_memory_dream_usage => "system/project_memory_dream_usage",
    project_memory_dream_started => "system/project_memory_dream_started",
    project_memory_dream_skip_disabled => "system/project_memory_dream_skip_disabled",
    project_memory_dream_skip_remote => "system/project_memory_dream_skip_remote",
    project_memory_dream_skip_lock => "system/project_memory_dream_skip_lock",
    project_memory_dream_skip_empty => "system/project_memory_dream_skip_empty",
    project_memory_update_stale => "system/project_memory_update_stale",
    project_memory_update_ambient => "system/project_memory_update_ambient",
    finishing_work => "system/finishing_work",
    project_memory_context => "context/project_memory_context",
    instructions_agents_md => "context/instructions_agents_md",
    refresh_session_start => "context/refresh_session_start",
    refresh_compaction => "context/refresh_compaction",
    session_context => "context/session_context",
    session_context_section => "context/session_context_section",
    git_status => "context/git_status",
    git_status_branch => "context/git_status_branch",
    git_status_main => "context/git_status_main",
    git_status_user => "context/git_status_user",
    git_status_status => "context/git_status_status",
    git_status_clean => "context/git_status_clean",
    git_status_commits => "context/git_status_commits",
    git_status_truncated => "context/git_status_truncated",
    // 计划模式（context.md §13，工作线 L11c）。
    plan_mode_full => "context/plan_mode_full",
    plan_mode_sparse => "context/plan_mode_sparse",
    plan_mode_subagent => "context/plan_mode_subagent",
    plan_mode_subagent_ask => "context/plan_mode_subagent_ask",
    plan_mode_exit => "context/plan_mode_exit",
    // bypass 模式的宣布（shell-permissions.md §4.9，修复线 F43）。
    auto_mode_bypass => "context/auto_mode_bypass",
    // 读过的文件在磁盘上被改动（tools-files.md §4.1，工作线 F70）。
    edited_text_file => "context/edited_text_file",
    edited_text_file_changes => "context/edited_text_file_changes",
    edited_text_file_hidden => "context/edited_text_file_hidden",
    // 别的机器：工具的 `machine` 参数与机器清单提醒（remote-exec.md §20.5，R3）；缺省机器总写出名字（deployment.md §23）。
    machine_param => "context/machine_param",
    machine_param_agent => "context/machine_param_agent",
    machines => "context/machines",
    machines_none => "context/machines_none",
    // 子代理的缺省机器断开时的提醒（F98，remote-exec.md §25.2.1）。
    machines_none_default => "context/machines_none_default",
    machine_line => "context/machine_line",
    machine_gone => "context/machine_gone",
    // 远端调用失败的说明：有没有执行、能不能重试、下一步做什么（remote-exec.md §23.6，F96）。
    remote_not_connected => "remote/not_connected",
    // 失败说明的最后半句：只对额外机器建议改在缺省机器上跑（deployment.md §23）。
    remote_instead => "remote/instead",
    remote_ended_unsent => "remote/ended_unsent",
    remote_ended_read => "remote/ended_read",
    remote_ended_unknown => "remote/ended_unknown",
    remote_ended_command => "remote/ended_command",
    remote_restarted => "remote/restarted",
    remote_restarted_command => "remote/restarted_command",
    // 远端命令的输出文件在那台机器上（F98，remote-exec.md §25.2.3）。
    remote_output_file => "remote/output_file",
    // 任务工具的周期提醒（agents.md §7.4，工作线 F70）。
    task_reminder => "context/task_reminder",
    task_reminder_tasks => "context/task_reminder_tasks",
}

/// 模板变量的开头与结尾。
const OPEN: &str = "{{";
const CLOSE: &str = "}}";

/// 填模板变量：`{{name}}` 换成 `vars` 里同名的值。只扫描模板本身一遍，值里出现的 `{{…}}`
/// 不会再被替换；模板里没有给值的变量原样保留（由各模板的测试保证不会发生）。
pub fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        match after.find(CLOSE) {
            Some(end) => {
                let key = &after[..end];
                match vars.iter().find(|(name, _)| *name == key) {
                    Some((_, value)) => out.push_str(value),
                    None => out.push_str(&rest[start..start + OPEN.len() + end + CLOSE.len()]),
                }
                rest = &after[end + CLOSE.len()..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Fork: Node's `renderSystemPromptTemplate` (`/\{\{(\w+)\}\}/g`), for text a user can edit (the memory prompt overrides): a
/// placeholder is `{{`, ASCII word characters, `}}`; anything else, a name with spaces included, stays as typed. Unlike
/// [`render`], `{{x{{name}}` still substitutes the inner `{{name}}`.
pub fn render_words(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let word = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        let closes = word > 0 && after[word..].starts_with(CLOSE);
        let value = closes
            .then(|| vars.iter().find(|(name, _)| *name == &after[..word]))
            .flatten();
        match value {
            Some((_, value)) => {
                out.push_str(&rest[..start]);
                out.push_str(value);
                rest = &after[word + CLOSE.len()..];
            }
            None => {
                // One character past the `{` that did not start a placeholder: `{{{name}}` still finds `{{name}}`.
                out.push_str(&rest[..=start]);
                rest = &rest[start + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// 模板里出现的变量名（测试用来核对调用方给全了变量）。
pub fn variables(template: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        names.push(&after[..end]);
        rest = &after[end + 2..];
    }
    names
}
