//! The assembler's `tool_result_reminder` (specs/fork-rust-nested-agents-md.md): the profile and incognito gates, the
//! live cwd, the miss cache, the compaction boundary, and the batch reservation. The discovery itself is replayed against
//! Node in `nested_node_golden_tests.rs`.

use std::sync::Arc;

use rust_cli_kernel_api::env::{EnvFacts, EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId, ToolUseId};
use rust_cli_kernel_api::incognito::{IncognitoProfile, IncognitoProfiles};
use rust_cli_kernel_api::message::{
    AssistantMessage, CompactBoundary, CompactTrigger, ContentBlock, Message, SystemMessage,
    ToolResultContent, UserMessage, UserOrigin,
};
use rust_cli_kernel_api::nested_instructions::{NestedCall, NestedReservation};
use rust_cli_kernel_api::orchestration::ContextBuilder;
use rust_cli_kernel_api::testing::{ManualClock, MemoryEnvironment, SequentialIds};
use serde_json::{Value, json};

use crate::config::InstructionLookup;
use crate::{ContextConfig, ContextPorts, NoListings, PromptAssembler, Surface};

struct Rig {
    context: PromptAssembler,
    env: Arc<MemoryEnvironment>,
    clock: Arc<ManualClock>,
    workspace: WorkspaceRef,
}

fn rig(lookup: InstructionLookup, env: MemoryEnvironment) -> Rig {
    let env = Arc::new(env);
    let clock = Arc::new(ManualClock::new(1_000_000));
    let mut config = ContextConfig::new(Surface::Print);
    config.instruction_lookup = lookup;
    let context = PromptAssembler::new(
        ContextPorts {
            info: env.clone(),
            files: env.clone(),
            shell: env.clone(),
            git: env.clone(),
            clock: clock.clone(),
            ids: Arc::new(SequentialIds::default()),
            listings: Arc::new(NoListings),
        },
        config,
    );
    Rig {
        context,
        env,
        clock,
        workspace: WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/w"),
        },
    }
}

fn environment() -> MemoryEnvironment {
    MemoryEnvironment::new(EnvFacts {
        cwd: EnvPath::new("/w"),
        platform: "linux".to_owned(),
        os_version: String::new(),
        shell: "bash".to_owned(),
        is_git_repo: false,
        home: Some(EnvPath::new("/Users/dev")),
        uid: None,
    })
    .with_file("/w/pkg/AGENTS.md", "pkg rules\n")
}

async fn remind(
    rig: &Rig,
    session: &str,
    (tool, input): (&str, Value),
    history: &[Message],
    reservation: &mut NestedReservation,
) -> Option<String> {
    let session = SessionId::new(session);
    let call = NestedCall {
        session: &session,
        workspace: &rig.workspace,
        tool,
        input: &input,
        text: "1\tsource",
    };
    rig.context
        .tool_result_reminder(call, history, reservation)
        .await
}

fn read_of(path: &str) -> (&'static str, Value) {
    ("Read", json!({ "file_path": path }))
}

fn delivered(reminder: &str) -> bool {
    reminder.contains("[nested-agents-md path=\"/w/pkg/AGENTS.md\" bytes=10]")
        && reminder.contains("Instructions from: pkg/AGENTS.md\npkg rules")
}

#[tokio::test]
async fn the_desktop_profile_delivers_a_nested_file_with_the_result() {
    let rig = rig(InstructionLookup::Node, environment());
    let mut reservation = NestedReservation::default();
    let got = remind(&rig, "s", read_of("/w/pkg/src/a.ts"), &[], &mut reservation).await;
    assert!(delivered(&got.expect("a reminder")));
    assert!(reservation.holds("/w/pkg/AGENTS.md"));
}

#[tokio::test]
async fn the_tui_and_print_profile_deliver_nothing_here() {
    let rig = rig(InstructionLookup::AllAncestors, environment());
    let mut reservation = NestedReservation::default();
    let got = remind(&rig, "s", read_of("/w/pkg/src/a.ts"), &[], &mut reservation).await;
    assert_eq!(got, None);
    assert_eq!(rig.env.stat_calls().0, 0);
}

#[tokio::test]
async fn an_incognito_session_without_project_instructions_does_no_io() {
    let profiles = IncognitoProfiles::default();
    profiles.record(&SessionId::new("locked"), Some(IncognitoProfile::LOCKDOWN));
    let mut rig = rig(InstructionLookup::Node, environment());
    rig.context = rig.context.with_incognito(profiles);
    let mut reservation = NestedReservation::default();
    let got = remind(
        &rig,
        "locked",
        read_of("/w/pkg/src/a.ts"),
        &[],
        &mut reservation,
    )
    .await;
    assert_eq!(got, None);
    assert_eq!(rig.env.stat_calls().0, 0);
    // The same call in a normal session delivers.
    let got = remind(
        &rig,
        "normal",
        read_of("/w/pkg/src/a.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert!(got.is_some());
}

#[tokio::test]
async fn a_tool_that_cannot_trigger_does_no_io() {
    let rig = rig(InstructionLookup::Node, environment());
    for (tool, input) in [
        ("WebFetch", json!({ "url": "https://example.com" })),
        ("Agent", json!({ "prompt": "x" })),
        ("mcp__server__tool", json!({ "file_path": "/w/pkg/a.ts" })),
        ("NotebookEdit", json!({ "notebook_path": "/w/pkg/a.ipynb" })),
    ] {
        let got = remind(
            &rig,
            "s",
            (tool, input),
            &[],
            &mut NestedReservation::default(),
        )
        .await;
        assert_eq!(got, None, "{tool}");
    }
    assert_eq!(rig.env.stat_calls(), (0, 0));
    assert_eq!(rig.env.reads(), 0);
}

#[tokio::test]
async fn bash_uses_the_live_cwd_of_the_session() {
    let rig = rig(InstructionLookup::Node, environment());
    let bash = ("Bash", json!({ "command": "cd pkg" }));
    let at_root = remind(
        &rig,
        "s",
        bash.clone(),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert_eq!(at_root, None);
    rig.env.set_shell_cwd("/w/pkg/src");
    let moved = remind(&rig, "s", bash, &[], &mut NestedReservation::default()).await;
    assert!(delivered(&moved.expect("a reminder")));
}

#[tokio::test]
async fn the_miss_cache_hides_a_new_file_until_it_expires() {
    let env = MemoryEnvironment::new(EnvFacts {
        cwd: EnvPath::new("/w"),
        platform: "linux".to_owned(),
        os_version: String::new(),
        shell: "bash".to_owned(),
        is_git_repo: false,
        home: None,
        uid: None,
    });
    let rig = rig(InstructionLookup::Node, env);
    // The stats one call makes without a candidate folder: the startup sources the rig resolves for itself.
    let before = rig.env.stat_calls().0;
    let outside = remind(
        &rig,
        "s",
        read_of("/other/x.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert_eq!(outside, None);
    let startup = rig.env.stat_calls().0 - before;
    let first = remind(
        &rig,
        "s",
        read_of("/w/pkg/a.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert_eq!(first, None);
    rig.env.set_file("/w/pkg/AGENTS.md", "pkg rules\n");
    rig.clock.advance(29_999);
    let before = rig.env.stat_calls().0;
    let cached = remind(
        &rig,
        "s",
        read_of("/w/pkg/a.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert_eq!(cached, None);
    assert_eq!(
        rig.env.stat_calls().0 - before,
        startup,
        "a cached miss is not stat'ed"
    );
    rig.clock.advance(1);
    let found = remind(
        &rig,
        "s",
        read_of("/w/pkg/a.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert!(delivered(&found.expect("a reminder")));
    // Another session has its own cache.
    let other = remind(
        &rig,
        "t",
        read_of("/w/pkg/a.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert!(other.is_some());
}

fn visible_reminder() -> Vec<Message> {
    let marker = crate::nested_node_history::marker("/w/pkg/AGENTS.md", 10);
    vec![
        Message::Assistant(AssistantMessage {
            id: MessageId::new("a"),
            content: vec![ContentBlock::ToolUse {
                id: ToolUseId::new("t"),
                name: "Read".to_owned(),
                input: json!({ "file_path": "/w/pkg/x.ts" }),
            }],
            model: "m".to_owned(),
            stop_reason: None,
            usage: None,
        }),
        Message::User(UserMessage {
            stall_execution: None,
            workflow_meta: None,
            epilogue_start: None,
            intent: None,
            id: MessageId::new("u"),
            content: vec![ContentBlock::ToolResult {
                tool_use_id: ToolUseId::new("t"),
                content: vec![ToolResultContent::Text {
                    text: format!(
                        "1\tx\n\n<system-reminder>\n{marker}\nintro\nInstructions from: pkg/AGENTS.md\npkg rules\n</system-reminder>"
                    ),
                }],
                is_error: false,
            }],
            origin: UserOrigin::ToolResult {
                assistant: MessageId::new("a"),
            },
        }),
    ]
}

#[tokio::test]
async fn a_compaction_boundary_makes_the_file_deliverable_again() {
    let rig = rig(InstructionLookup::Node, environment());
    let mut history = visible_reminder();
    let seen = remind(
        &rig,
        "s",
        read_of("/w/pkg/a.ts"),
        &history,
        &mut NestedReservation::default(),
    )
    .await;
    assert_eq!(seen, None, "the marker is visible");
    history.push(Message::System(SystemMessage::CompactBoundary(
        CompactBoundary {
            id: MessageId::new("boundary"),
            trigger: CompactTrigger::Auto,
            pre_tokens: 1,
            summary: MessageId::new("summary"),
            preserved: None,
            discovered_tools: Vec::new(),
        },
    )));
    let again = remind(
        &rig,
        "s",
        read_of("/w/pkg/a.ts"),
        &history,
        &mut NestedReservation::default(),
    )
    .await;
    assert!(delivered(&again.expect("a reminder after the boundary")));
}

#[tokio::test]
async fn two_calls_of_one_response_deliver_a_shared_file_once() {
    let rig = rig(InstructionLookup::Node, environment());
    let mut reservation = NestedReservation::default();
    let first = remind(&rig, "s", read_of("/w/pkg/a.ts"), &[], &mut reservation).await;
    let second = remind(&rig, "s", read_of("/w/pkg/b.ts"), &[], &mut reservation).await;
    assert!(first.is_some());
    assert_eq!(second, None);
    // A new response has a new reservation, and the history does not show the file yet.
    let next = remind(
        &rig,
        "s",
        read_of("/w/pkg/c.ts"),
        &[],
        &mut NestedReservation::default(),
    )
    .await;
    assert!(next.is_some());
}

#[tokio::test]
async fn an_unreadable_nested_file_is_skipped_without_failing_the_call() {
    let env = environment()
        .with_bytes("/w/bin/AGENTS.md", b"a\x00b")
        .with_stat_error("/w/err/AGENTS.md");
    let rig = rig(InstructionLookup::Node, env);
    for path in ["/w/bin/x.ts", "/w/err/x.ts", "/w/nowhere/x.ts"] {
        let got = remind(
            &rig,
            "s",
            read_of(path),
            &[],
            &mut NestedReservation::default(),
        )
        .await;
        assert_eq!(got, None, "{path}");
    }
}

/// The model's request is the active history: the compaction boundary's preserved segment comes back after the summary.
/// A reminder in it is visible, so it counts (as `kernel_api::history::active` shows it).
#[tokio::test]
async fn a_reminder_in_the_preserved_segment_still_counts() {
    use rust_cli_kernel_api::message::PreservedSegment;
    let rig = rig(InstructionLookup::Node, environment());
    let mut history = visible_reminder();
    history.push(Message::System(SystemMessage::CompactBoundary(
        CompactBoundary {
            id: MessageId::new("boundary"),
            trigger: CompactTrigger::Auto,
            pre_tokens: 1,
            summary: MessageId::new("summary"),
            preserved: Some(PreservedSegment {
                head: MessageId::new("a"),
                anchor: MessageId::new("summary"),
                tail: MessageId::new("u"),
            }),
            discovered_tools: Vec::new(),
        },
    )));
    history.push(Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("summary"),
        content: vec![ContentBlock::Text {
            text: "summary".to_owned(),
        }],
        origin: UserOrigin::CompactSummary,
    }));
    let got = remind(
        &rig,
        "s",
        read_of("/w/pkg/a.ts"),
        &history,
        &mut NestedReservation::default(),
    )
    .await;
    assert_eq!(got, None, "the preserved reminder is visible to the model");
}
