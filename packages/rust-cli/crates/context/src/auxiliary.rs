//! 摘要请求（`QuerySource::Compact`）的宣布（docs/specs/rust-cli/context.md §4.1）。
//!
//! 上下文宣布对 auxiliary 来源（摘要请求）
//! 也跑：规则文件、会话上下文、日期只在这次请求的消息里还没有时宣布。压缩裁掉开头时它们随第一组被裁掉，
//! 摘要请求就重新带上它们（例如 `Today's date is …`）。

use rust_cli_kernel_api::incognito::IncognitoKey;
use rust_cli_kernel_api::message::{AttachmentMessage, Message};
use rust_cli_kernel_api::orchestration::ContextRequest;

use crate::project_memory::MemoryView;
use crate::render::{attachments, since_boundary};
use crate::{PromptAssembler, announce, instructions, session_context};

impl PromptAssembler {
    /// 顺序同上下文宣布：规则文件、会话上下文、日期。
    ///
    /// 缺陷修复（L25）：原来摘要请求一律不宣布，裁掉开头后摘要请求里没有日期；应补上消息里
    /// 没有的宣布。规则文件直接读、不进读取缓存：缓存按主线程的压缩边界失效，摘要请求的消息里没有边界。
    pub(crate) async fn auxiliary_announcements(
        &self,
        request: &ContextRequest,
        history: &[Message],
    ) -> Vec<AttachmentMessage> {
        let window = since_boundary(history);
        let missing = |source: &str| attachments(window, source).next().is_none();
        let mut out = Vec::new();
        // Fork: a child's summary request follows the child's context (rule 15 of the runtime-config spec): none of
        // the two with `injectAgentsMd: false`, and no git status for a desktop child.
        let inject = request.inject_agents_md;
        let git_status = inject && (self.config.subagent_git_status || request.agent.is_none());
        if let Ok(facts) = self.ports.info.facts(&request.workspace).await {
            if inject && missing(instructions::SOURCE) {
                let memory = self.memory(request).await;
                let loaded = self.load_rule_files(request, &facts, memory.as_ref()).await;
                let layout = instructions::Layout {
                    unreadable: &loaded.unreadable,
                    index_as_context: memory
                        .as_ref()
                        .and_then(MemoryView::project)
                        .is_some_and(|project| project.index_as_context),
                    js_trim: self.config.instruction_lookup
                        == crate::config::InstructionLookup::Node,
                };
                out.extend(
                    instructions::announce_with(
                        window,
                        &loaded.files,
                        instructions::Reason::SessionStart,
                        layout,
                    )
                    .map(|found| self.attachment(instructions::SOURCE, found)),
                );
            }
            if git_status
                && missing(session_context::SOURCE)
                && !self.excludes(request, IncognitoKey::Environment)
            {
                let git = self.ports.git.as_ref();
                out.extend(
                    session_context::announce(git, &request.workspace, &facts, window)
                        .await
                        .map(|found| self.attachment(session_context::SOURCE, found)),
                );
            }
        }
        if missing(announce::DATE) {
            out.extend(
                announce::date(window, &self.ports.clock.today())
                    .map(|found| self.attachment(announce::DATE, found)),
            );
        }
        out
    }
}
