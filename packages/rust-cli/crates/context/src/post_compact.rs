//! 压缩附件里的上下文（docs/specs/rust-cli/compact.md §3.4）。
//!
//! 压缩收尾时生成附件：重读的文件之后是计划文件与计划模式提醒，再是延迟工具、agent、MCP instructions 的清单增量（按保留段
//! 算），然后是环境段与模型身份（保留段里没有时从压缩前带过来）。这里用与当步
//! attachment 相同的增量函数生成，compact 经 kernel-api [`PostCompactContext`] 调用（只在主线程的压缩里调，由
//! compact 决定）。

use async_trait::async_trait;
use rust_cli_kernel_api::compaction::PostCompactContext;
use rust_cli_kernel_api::incognito::IncognitoKey;
use rust_cli_kernel_api::message::{AttachmentMessage, Message};
use rust_cli_kernel_api::orchestration::{ContextRequest, OrchestrationError};

use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_memory::entrypoint::ENTRYPOINT;

use crate::project_memory::MemoryView;
use crate::system::AGENT_TOOL;
use crate::{PromptAssembler, announce, environment, invoked, language, listings, mcp};

impl PromptAssembler {
    /// 压缩附件；`history` 是压缩前的全部历史（调用过的 skill 从它取），没有时不带 skill。
    async fn post_compact_parts(
        &self,
        request: ContextRequest,
        history: Option<&[Message]>,
        kept: &[Message],
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        let current = self.ports.listings.listings_for(&request, kept).await?;
        let instructions = self.ports.listings.mcp_instructions(&request).await?;
        let mut out = Vec::new();
        // Node order: file restore (compact engine, before these) → plan file → plan reminder.
        out.extend(self.post_compact_plan_file(&request).await);
        out.extend(self.post_compact_plan_mode(&request).await);
        // 调用过的 skill（compact.md §3.4）：计划模式之后、清单之前。
        if let Some(history) = history {
            let skills = self
                .ports
                .listings
                .invoked_skills(&request, history)
                .await?;
            out.extend(
                invoked::announce(skills, kept)
                    .map(|found| self.attachment(invoked::SOURCE, found)),
            );
        }
        out.extend(
            listings::deferred_for_request(kept, &current.deferred_tools, &request)
                .map(|found| self.attachment(listings::DEFERRED_TOOLS, found)),
        );
        if request.tool_names.iter().any(|tool| tool == AGENT_TOOL) {
            out.extend(
                listings::agents(kept, &current.agents)
                    .map(|found| self.attachment(listings::AGENTS, found)),
            );
        }
        out.extend(
            mcp::announce(kept, &instructions).map(|found| self.attachment(mcp::SOURCE, found)),
        );
        // F10：环境段与模型身份以前由压缩后下一步的上下文宣布；当步 attachment 改在输入与工具轮之后产生后，
        // 放进压缩附件，排在清单之后。
        // Fork: incognito without `environment` announces neither the environment nor the model here either.
        // Fork (specs/fork-rust-reply-language.md): the reply language is restated after the model identity, outside the
        // environment gate (Node `restateLatestAnnouncements`); it asks the Host for nothing.
        // Only with a reader installed (the desktop app-server): a session resumed in the TUI or `-p` persists no reminder (L11).
        let language = history
            .filter(|_| self.reply_language.is_some())
            .and_then(|pre| language::restate(pre, kept))
            .map(|found| self.attachment(rust_cli_kernel_api::reply_language::SOURCE, found));
        if self.excludes(&request, IncognitoKey::Environment) {
            out.extend(language);
            return Ok(out);
        }
        let facts = self.facts(&request).await;
        // A refused Gen UI directory must not drop the other compaction attachments (the engine swallows an error
        // here); the next step's announcement fails the request and adds the Desktop part once it can be named.
        let desktop = self.desktop_facts(&request).await.ok().flatten();
        if let Some(shown) = self.shown_facts(&request, facts.as_ref()).await {
            out.extend(
                environment::announce(
                    kept,
                    &shown,
                    &self.config.additional_directories,
                    desktop.as_ref(),
                )
                .map(|found| self.attachment(environment::SOURCE, found)),
            );
        }
        out.extend(
            announce::model(
                kept,
                &request.selection,
                self.config.communication == crate::CommunicationPrompt::Node,
            )
            .map(|found| self.attachment(announce::MODEL, found)),
        );
        out.extend(language);
        Ok(out)
    }
}

#[async_trait]
impl PostCompactContext for PromptAssembler {
    /// 缺陷修复（L25）：原来压缩不生成清单，下一步由 context 宣布，排在环境段之后；清单应在
    /// 压缩附件里、环境段之前。生成在这里、提交在边界之后，下一步的增量看到它们就不再宣布。
    async fn post_compact(
        &self,
        request: ContextRequest,
        kept: &[Message],
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        self.post_compact_parts(request, None, kept).await
    }

    async fn post_compact_with_history(
        &self,
        request: ContextRequest,
        history: &[Message],
        kept: &[Message],
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        self.post_compact_parts(request, Some(history), kept).await
    }

    async fn leading(
        &self,
        request: ContextRequest,
        kept: &[Message],
        boundary: &rust_cli_kernel_api::ids::MessageId,
    ) -> Result<Vec<AttachmentMessage>, OrchestrationError> {
        Ok(self
            .leading_announcements(&request, kept, boundary.clone())
            .await)
    }

    async fn restore_exclusions(&self, request: &ContextRequest) -> Vec<String> {
        let mut out = Vec::new();
        if let Some((plan, _)) = self.plan_file(request).await {
            out.push(plan.as_str().to_owned());
        }
        if let Some(files) = self.rules.current(&request.session) {
            out.extend(files.iter().map(|file| file.path.clone()));
        }
        // The auto profile excludes its MEMORY.md whatever the incognito profile says; the project profile only when the
        // session has project memory.
        if let Some(facts) = self.facts(request).await {
            let style = PathStyle::of_platform(&facts.platform);
            match self.memory_roots {
                None => {
                    if let Some(dir) = &self.config.memory_dir {
                        out.push(style.join(dir.trim_end_matches(['/', '\\']), &[ENTRYPOINT]));
                    }
                }
                Some(_) => {
                    if let Some(MemoryView::Project(project)) = self.memory(request).await {
                        out.push(project.index_path(style));
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }
}
