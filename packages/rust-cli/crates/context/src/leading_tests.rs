//! The announcements a compaction with a kept tail puts before the summary (Node `buildCompactLeadingAnnouncements`,
//! specs/fork-rust-compaction-context-order.md).

use std::sync::Arc;

use rust_cli_kernel_api::compaction::PostCompactContext;
use rust_cli_kernel_api::env::{EnvFacts, EnvPath, WorkspaceRef};
use rust_cli_kernel_api::env_git::{GitSnapshot, GitStatus};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId};
use rust_cli_kernel_api::message::{
    AssistantMessage, CompactBoundary, CompactTrigger, ContentBlock, StopReason, UserMessage,
    UserOrigin,
};
use rust_cli_kernel_api::model::ModelSelection;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::testing::{FixedClock, MemoryEnvironment, SequentialIds};

use super::*;

fn environment() -> MemoryEnvironment {
    MemoryEnvironment::new(EnvFacts {
        cwd: EnvPath::new("/Users/dev/w"),
        platform: "linux".to_owned(),
        os_version: "Linux 6.8.0".to_owned(),
        shell: "bash".to_owned(),
        is_git_repo: true,
        home: Some(EnvPath::new("/Users/dev")),
        uid: None,
    })
    .with_file("/Users/dev/w/AGENTS.md", "project rules")
    .with_git(GitStatus::Repository(GitSnapshot {
        branch: "main".to_owned(),
        default_branch: "main".to_owned(),
        status: String::new(),
        recent_commits: "abc1234 first".to_owned(),
        user_name: None,
    }))
}

fn assembler() -> PromptAssembler {
    assembler_with(ContextConfig::new(Surface::Print))
}

fn assembler_with(config: ContextConfig) -> PromptAssembler {
    let env = Arc::new(environment());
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

fn request() -> ContextRequest {
    ContextRequest {
        tool_names: vec!["Read".to_owned()],
        ..ContextRequest::new(
            SessionId::new("s"),
            WorkspaceRef {
                environment: EnvironmentId::new("local"),
                root: EnvPath::new("/Users/dev/w"),
            },
            QuerySource::MainThread,
            PermissionMode::Default,
            ModelSelection::new("p".to_owned(), rust_cli_base::models::GLM_5_3.to_owned()),
        )
    }
}

fn text(id: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text {
        text: id.to_owned(),
    }]
}

fn assistant(id: &str) -> Message {
    Message::Assistant(AssistantMessage {
        id: MessageId::new(id),
        content: text("kept reply"),
        model: "m".to_owned(),
        stop_reason: Some(StopReason::EndTurn),
        usage: None,
    })
}

fn summary() -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("msg_summary"),
        content: text("summary"),
        origin: UserOrigin::CompactSummary,
    })
}

fn boundary(id: &str) -> Message {
    Message::System(SystemMessage::CompactBoundary(CompactBoundary {
        id: MessageId::new(id),
        trigger: CompactTrigger::Reactive,
        pre_tokens: 1,
        summary: MessageId::new("msg_summary"),
        preserved: None,
        discovered_tools: Vec::new(),
    }))
}

fn sources(items: &[AttachmentMessage]) -> Vec<&str> {
    items.iter().map(|item| item.source.as_str()).collect()
}

/// A kept tail with no announcement gets the rule files, the git status and the date, in the order the step adds them,
/// and the step that follows adds none of them again after the tail.
#[tokio::test]
async fn a_kept_tail_without_announcements_gets_rules_git_and_date_first() {
    let context = assembler();
    let kept = vec![assistant("msg_kept")];
    let leading = context
        .leading(request(), &kept, &MessageId::new("msg_boundary"))
        .await
        .unwrap();
    assert_eq!(
        sources(&leading),
        ["instructions", "session_context", "date"]
    );
    // A full block, not a delta.
    assert!(leading[0].data["changed"].is_null());

    let mut history = vec![boundary("msg_boundary")];
    history.extend(leading.into_iter().map(Message::Attachment));
    history.push(summary());
    history.extend(kept);
    let next = context.step(request(), &history).await.unwrap();
    for source in ["instructions", "session_context", "date"] {
        assert!(
            !sources(&next.attachments).contains(&source),
            "the step after the compaction announces {source} again: {:?}",
            sources(&next.attachments)
        );
    }
}

/// Sources the kept tail already has are not repeated before the summary: the rule files and git status by presence,
/// the date by source (a stale date stays for the next step to change).
#[tokio::test]
async fn sources_in_the_kept_tail_are_not_announced_again() {
    let context = assembler();
    let mut earlier = vec![Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("msg_first"),
        content: text("hi"),
        origin: UserOrigin::Human,
    })];
    let first = context.step(request(), &earlier).await.unwrap();
    earlier.extend(first.attachments.into_iter().map(Message::Attachment));
    let leading = context
        .leading(request(), &earlier, &MessageId::new("msg_boundary"))
        .await
        .unwrap();
    assert!(sources(&leading).is_empty(), "{:?}", sources(&leading));

    // The date alone, stale: the leading group still leaves it to the next step.
    let kept: Vec<Message> = earlier
        .into_iter()
        .filter(|message| match message {
            Message::Attachment(attachment) => attachment.source == "date",
            _ => false,
        })
        .map(|message| match message {
            Message::Attachment(mut attachment) => {
                attachment.data = serde_json::json!({"date": "2000-01-01"});
                Message::Attachment(attachment)
            }
            other => other,
        })
        .collect();
    let leading = context
        .leading(request(), &kept, &MessageId::new("msg_boundary2"))
        .await
        .unwrap();
    assert_eq!(sources(&leading), ["instructions", "session_context"]);
}

/// Node announces no attribution reminder anywhere (there is no such source in core), so under the desktop's Node
/// communication prompt neither the group before the summary nor any step carries one. The TUI and `-p` keep it.
#[tokio::test]
async fn the_attribution_is_left_out_under_the_node_communication_prompt() {
    let with_bash = ContextRequest {
        tool_names: vec!["Bash".to_owned()],
        ..request()
    };
    let kept = vec![assistant("msg_kept")];
    let lean = assembler();
    let leading = lean
        .leading(with_bash.clone(), &kept, &MessageId::new("msg_boundary"))
        .await
        .unwrap();
    assert_eq!(
        sources(&leading),
        [
            "instructions",
            "session_context",
            "date",
            "remote_session_change"
        ]
    );
    let node = assembler_with(ContextConfig {
        communication: crate::CommunicationPrompt::Node,
        ..ContextConfig::new(Surface::Print)
    });
    let leading = node
        .leading(with_bash.clone(), &kept, &MessageId::new("msg_boundary"))
        .await
        .unwrap();
    assert_eq!(
        sources(&leading),
        ["instructions", "session_context", "date"]
    );
    let first = node.build(with_bash, &[]).await.unwrap();
    assert!(
        !sources(&first.attachments).contains(&"remote_session_change"),
        "{:?}",
        sources(&first.attachments)
    );
}

/// Node runs `buildCompactLeadingAnnouncements` for a subagent too (`compact-active.ts:603` has no subagent gate). The
/// child's own rules decide what it gets: no rule files with `injectAgentsMd: false`, and no repository status on the
/// desktop (Node's child context has no project context). The date is announced like for any runtime.
#[tokio::test]
async fn a_subagent_group_follows_the_child_rules() {
    let kept = vec![assistant("msg_kept")];
    let child = ContextRequest {
        agent: Some(rust_cli_kernel_api::ids::AgentId::new("agent_1")),
        ..request()
    };
    let desktop = assembler_with(ContextConfig {
        subagent_git_status: false,
        communication: crate::CommunicationPrompt::Node,
        ..ContextConfig::new(Surface::Print)
    });
    let leading = desktop
        .leading(child.clone(), &kept, &MessageId::new("msg_boundary"))
        .await
        .unwrap();
    assert_eq!(sources(&leading), ["instructions", "date"]);
    let no_rules = ContextRequest {
        inject_agents_md: false,
        ..child
    };
    let leading = desktop
        .leading(no_rules, &kept, &MessageId::new("msg_boundary"))
        .await
        .unwrap();
    assert_eq!(sources(&leading), ["date"]);
}
