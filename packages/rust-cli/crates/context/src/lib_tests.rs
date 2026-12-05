use std::sync::Arc;

use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, SessionId};
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::side_request::SideSource;
use rust_cli_kernel_api::testing::{FixedClock, SequentialIds, UnusedEnvironment};

use super::*;

fn request(source: QuerySource) -> ContextRequest {
    ContextRequest::new(
        SessionId::new("s"),
        WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/w"),
        },
        source,
        PermissionMode::Default,
        ModelSelection::new("p".to_owned(), rust_cli_base::models::GLM_5_3.to_owned()),
    )
}

fn assembler() -> PromptAssembler {
    assembler_with(ContextConfig::new(Surface::Print))
}

fn assembler_with(config: ContextConfig) -> PromptAssembler {
    let env = Arc::new(UnusedEnvironment);
    PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: env.clone(),
            shell: env.clone(),
            git: env,
            clock: Arc::new(FixedClock(1_792_224_000_000)),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        config,
    )
}

/// 回合从一条人类输入开始。
fn prompt() -> Vec<Message> {
    vec![Message::User(rust_cli_kernel_api::message::UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: rust_cli_kernel_api::ids::MessageId::new("msg_u"),
        content: vec![rust_cli_kernel_api::message::ContentBlock::Text {
            text: "hi".to_owned(),
        }],
        origin: rust_cli_kernel_api::message::UserOrigin::Human,
    })]
}

#[tokio::test]
async fn the_main_thread_gets_its_announcements_without_environment_facts() {
    let built = assembler()
        .step(request(QuerySource::MainThread), &prompt())
        .await
        .unwrap();
    assert_eq!(built.system.len(), 3);
    let sources: Vec<&str> = built
        .attachments
        .iter()
        .map(|item| item.source.as_str())
        .collect();
    // 没有 Bash 工具时不宣布署名。
    assert_eq!(sources, ["model", "total_tokens_reminder", "date"]);
    assert!(
        built
            .attachments
            .iter()
            .all(|item| item.text.starts_with("<system-reminder>\n"))
    );
    assert_eq!(
        built.attachments[2].text,
        "<system-reminder>\nToday's date is 2026-10-17.\n</system-reminder>"
    );
}

#[tokio::test]
async fn the_attribution_needs_the_bash_tool() {
    let mut with_bash = request(QuerySource::MainThread);
    with_bash.tool_names = vec!["Bash".to_owned()];
    let built = assembler().build(with_bash, &[]).await.unwrap();
    assert_eq!(
        built.attachments.last().map(|item| item.source.as_str()),
        Some("remote_session_change")
    );
}

#[tokio::test]
async fn other_query_sources_get_no_announcements() {
    let built = assembler()
        .build(request(QuerySource::Side(SideSource::SessionTitle)), &[])
        .await
        .unwrap();
    assert!(built.attachments.is_empty());
    assert_eq!(built.system.len(), 3);
    // 摘要请求只补消息里没有的宣布（context.md §4.1）：这里没有执行环境事实，只有日期。
    let built = assembler()
        .build(request(QuerySource::Compact), &[])
        .await
        .unwrap();
    let sources: Vec<&str> = built
        .attachments
        .iter()
        .map(|item| item.source.as_str())
        .collect();
    assert_eq!(sources, ["date"]);
}

/// F10（query.md §1.1）：主线程的一步拆成两个时点。当步的 attachment（模型、剩余 token…）
/// 只在 `turn_attachments` 里，`build` 只给上下文宣布（日期、署名）；摘要与旁路请求没有当步的
/// attachment（子代理见 `subagent_tests.rs`，F16）。旧代码在 `build` 里一次给出全部，`turn_attachments` 是缺省的空表。
#[tokio::test]
async fn the_main_thread_step_splits_turn_attachments_from_announcements() {
    let assembler = assembler();
    let turn = assembler
        .turn_attachments(request(QuerySource::MainThread), &prompt())
        .await
        .unwrap();
    let turn: Vec<&str> = turn.iter().map(|item| item.source.as_str()).collect();
    assert_eq!(turn, ["model", "total_tokens_reminder"]);
    let built = assembler
        .build(request(QuerySource::MainThread), &prompt())
        .await
        .unwrap();
    let announced: Vec<&str> = built
        .attachments
        .iter()
        .map(|item| item.source.as_str())
        .collect();
    assert_eq!(announced, ["date"]);
    for source in [
        QuerySource::Compact,
        QuerySource::Side(SideSource::SessionTitle),
    ] {
        let turn = assembler
            .turn_attachments(request(source), &prompt())
            .await
            .unwrap();
        assert!(turn.is_empty());
    }
}

/// 剩余 token 跨压缩（工作线 F82）：压缩前这次输入里用掉的不因压缩归还，压缩之后的工具轮照样从输入那一刻算。
/// 以前只看边界之后的历史，压缩之后回到满额。
#[tokio::test]
async fn the_tokens_left_do_not_reset_at_a_compaction() {
    use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
    use rust_cli_kernel_api::message::{
        AssistantMessage, CompactBoundary, CompactTrigger, ContentBlock, ToolResultContent, Usage,
        UserMessage, UserOrigin,
    };
    let round = |index: &str, input_tokens: u64| {
        let assistant = MessageId::new(format!("a{index}"));
        [
            Message::Assistant(AssistantMessage {
                id: assistant.clone(),
                content: vec![ContentBlock::ToolUse {
                    id: ToolUseId::new(format!("t{index}")),
                    name: "Read".to_owned(),
                    input: serde_json::json!({}),
                }],
                model: "m".to_owned(),
                stop_reason: None,
                usage: Some(Usage {
                    input_tokens,
                    output_tokens: 16,
                    ..Usage::default()
                }),
            }),
            Message::User(UserMessage {
                stall_execution: None,
                workflow_meta: None,
                epilogue_start: None,
                intent: None,
                id: MessageId::new(format!("r{index}")),
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: ToolUseId::new(format!("t{index}")),
                    content: vec![ToolResultContent::Text {
                        text: "ok".to_owned(),
                    }],
                    is_error: false,
                }],
                origin: UserOrigin::ToolResult { assistant },
            }),
        ]
    };
    let mut history = prompt();
    history.extend(round("1", 990_000));
    history.push(Message::System(SystemMessage::CompactBoundary(
        CompactBoundary {
            id: MessageId::new("b"),
            trigger: CompactTrigger::Auto,
            pre_tokens: 990_016,
            summary: MessageId::new("s"),
            preserved: None,
            discovered_tools: Vec::new(),
        },
    )));
    history.push(Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("s"),
        content: vec![ContentBlock::Text {
            text: "summary".to_owned(),
        }],
        origin: UserOrigin::CompactSummary,
    }));
    history.extend(round("2", 10));
    let turn = assembler()
        .turn_attachments(request(QuerySource::MainThread), &history)
        .await
        .unwrap();
    let tokens = turn
        .iter()
        .find(|item| item.source == "total_tokens_reminder")
        .unwrap();
    // 压缩前的 990,016（990,000 + 16）滚进累计，加上压缩之后这一轮的 10 + 16。
    assert!(
        tokens.text.contains("14009958 tokens left"),
        "{}",
        tokens.text
    );
}

/// Fork: without the token budget neither the system prompt section nor the per-step reminder mentions
/// `<total_tokens>`.
#[tokio::test]
async fn without_the_token_budget_nothing_mentions_total_tokens() {
    let mut config = ContextConfig::new(Surface::Interactive);
    config.token_budget = false;
    let built = assembler_with(config)
        .step(request(QuerySource::MainThread), &prompt())
        .await
        .unwrap();
    let system: String = built
        .system
        .iter()
        .map(|block| block.text.as_str())
        .collect();
    assert!(!system.contains("total_tokens"), "{system}");
    assert!(
        built
            .attachments
            .iter()
            .all(|item| item.source != "total_tokens_reminder")
    );
}

/// Fork: the step after a tool result (where the reminder folds into the provider-visible `tool_result`) adds no
/// `total_tokens_reminder` without the budget, and adds one with it.
#[tokio::test]
async fn without_the_token_budget_a_tool_result_step_adds_no_reminder() {
    use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
    use rust_cli_kernel_api::message::{ContentBlock, ToolResultContent, UserMessage, UserOrigin};
    let mut history = prompt();
    history.push(Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("r1"),
        content: vec![ContentBlock::ToolResult {
            tool_use_id: ToolUseId::new("t1"),
            content: vec![ToolResultContent::Text {
                text: "ok".to_owned(),
            }],
            is_error: false,
        }],
        origin: UserOrigin::ToolResult {
            assistant: MessageId::new("a1"),
        },
    }));
    let count = |budget: bool| {
        let mut config = ContextConfig::new(Surface::Interactive);
        config.token_budget = budget;
        let assembler = assembler_with(config);
        let history = history.clone();
        async move {
            assembler
                .step(request(QuerySource::MainThread), &history)
                .await
                .unwrap()
                .attachments
                .iter()
                .filter(|item| item.source == "total_tokens_reminder")
                .count()
        }
    };
    assert_eq!(count(true).await, 1);
    assert_eq!(count(false).await, 0);
}

/// Fork (specs/fork-rust-agent-parity.md, "Incognito sessions"): `outputStyle` and `systemPromptOverrides` drop the
/// configured output style and the `--append-system-prompt` text; a normal session keeps them.
#[tokio::test]
async fn an_incognito_profile_drops_the_output_style_and_prompt_overrides() {
    use rust_cli_kernel_api::incognito::{IncognitoProfile, IncognitoProfiles};
    let profiles = IncognitoProfiles::default();
    profiles.record(&SessionId::new("locked"), Some(IncognitoProfile::LOCKDOWN));
    let styled = {
        let mut config = ContextConfig::new(Surface::Print);
        config.append_system_prompt = Some("APPENDED-TEXT".to_owned());
        config.output_style = Some(OutputStyle {
            name: "Explanatory".to_owned(),
            keep_coding_instructions: true,
        });
        assembler_with(config).with_incognito(profiles.clone())
    };
    let plain = assembler().with_incognito(profiles);
    async fn system(assembler: &PromptAssembler, session: &str) -> Vec<String> {
        let mut request = request(QuerySource::MainThread);
        request.session = SessionId::new(session);
        assembler
            .build(request, &[])
            .await
            .unwrap()
            .system
            .iter()
            .map(|block| block.text.clone())
            .collect()
    }
    let normal = system(&styled, "s").await;
    assert!(normal.iter().any(|text| text.contains("APPENDED-TEXT")));
    assert_ne!(normal, system(&plain, "s").await);
    assert_eq!(
        system(&styled, "locked").await,
        system(&plain, "locked").await
    );
}

/// Fork (execution worktree notice): the request's fact reaches the system prompt and the `/context` sections; a plain
/// request has neither.
#[tokio::test]
async fn the_requests_worktree_fact_reaches_the_system_prompt() {
    let line = "- Execution worktree: this session runs in a linked git worktree of /w (branch feat/a); file changes stay in the worktree until they are merged.";
    let fact = rust_cli_kernel_api::session_ops::ExecutionWorktreeFact {
        path: EnvPath::new("/w/.wt/a"),
        workspace: EnvPath::new("/w"),
        branch: Some("feat/a".to_owned()),
        missing: false,
    };
    let with = ContextRequest {
        execution_worktree: Some(fact),
        ..request(QuerySource::MainThread)
    };
    let assembler = assembler();
    let built = assembler.build(with.clone(), &prompt()).await.unwrap();
    let system: String = built
        .system
        .iter()
        .map(|block| block.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        system.contains(&format!("# Environment\n{line}")),
        "{system}"
    );
    let plain = assembler
        .build(request(QuerySource::MainThread), &prompt())
        .await
        .unwrap();
    assert!(
        plain
            .system
            .iter()
            .all(|block| !block.text.contains("Execution worktree"))
    );
    let analysis = assembler.analysis(&with, &[]).await.unwrap();
    assert!(
        analysis
            .sections
            .iter()
            .any(|section| section.name == "Execution Worktree")
    );
}

/// Slice 3 layer B: after the user takes an off-peak run over, the loop asks for the identity of the new model. It is
/// compared with the history, so the same model is not announced twice.
#[tokio::test]
async fn the_model_announcement_follows_the_request_model_against_the_history() {
    let context = assembler();
    let mut opus = request(QuerySource::MainThread);
    opus.selection =
        ModelSelection::new("p".to_owned(), rust_cli_base::models::OPUS_5_5.to_owned());
    let first = context
        .model_announcement(opus.clone(), &prompt())
        .await
        .unwrap()
        .expect("an unannounced model is announced");
    assert!(first.text.contains(rust_cli_base::models::OPUS_5_5));
    let mut history = prompt();
    history.push(Message::Attachment(first));
    assert!(
        context
            .model_announcement(opus, &history)
            .await
            .unwrap()
            .is_none()
    );
    let next = context
        .model_announcement(request(QuerySource::MainThread), &history)
        .await
        .unwrap()
        .expect("a changed model is announced");
    assert!(next.text.contains(rust_cli_base::models::GLM_5_3));
    assert!(
        context
            .model_announcement(request(QuerySource::Compact), &history)
            .await
            .unwrap()
            .is_none(),
        "a side request announces nothing"
    );
}
