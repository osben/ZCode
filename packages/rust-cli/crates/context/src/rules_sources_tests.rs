//! The instruction sources of the desktop app-server (specs/fork-rust-agent-parity.md, "Project instruction file lookup on
//! the desktop app-server", section "Sources"). Under the Node profile the desktop loads what Node loads: the user file,
//! the one project `AGENTS.md` (raw bytes, first 100 KiB) and, per touched folder, one nested `AGENTS.md` (first 16 KiB).
//! The goldens `tests/golden/instruction-sources.json` are written by Node's own code
//! (`scripts/rust-cli/instruction-lookup-goldens.ts`); the TUI and print profile keep every source.
use std::sync::Arc;

use rust_cli_kernel_api::env::{EnvFacts, EnvPath, WorkspaceRef};
use rust_cli_kernel_api::env_git::{GitSnapshot, GitStatus};
use rust_cli_kernel_api::ids::{EnvironmentId, MessageId, SessionId, ToolUseId};
use rust_cli_kernel_api::message::{
    AssistantMessage, CompactBoundary, CompactTrigger, ContentBlock, Message, ToolResultContent,
    UserMessage, UserOrigin,
};
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::testing::{FixedClock, MemoryEnvironment, SequentialIds};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::InstructionLookup;
use crate::instructions::{self, Reason};
use crate::rules::Kind;
use crate::rules_lookup_tests::{facts, scope, summary, workspace};
use crate::{ContextConfig, ContextPorts, NoListings, PromptAssembler, Surface};

const GOLDEN: &str = include_str!("../tests/golden/instruction-sources.json");

fn golden() -> Value {
    serde_json::from_str(GOLDEN).unwrap()
}

/// The text of a golden file: a string, or `[text, repeat]` parts.
fn text_of(spec: &Value) -> String {
    match spec {
        Value::String(text) => text.clone(),
        other => other["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                let part = part.as_array().unwrap();
                part[0]
                    .as_str()
                    .unwrap()
                    .repeat(part[1].as_u64().unwrap() as usize)
            })
            .collect(),
    }
}

fn environment(case: &Value, cwd: &str, home: &str) -> MemoryEnvironment {
    let mut env = MemoryEnvironment::new(facts(cwd, home));
    for (path, spec) in case["files"].as_object().unwrap() {
        env = env.with_file(&format!("/t/{path}"), &text_of(spec));
    }
    if let Some(git) = case["git"].as_array() {
        for dir in git {
            env = env.with_file(&format!("/t/{}/.git/HEAD", dir.as_str().unwrap()), "ref");
        }
    }
    env
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn every_golden_scenario_announces_what_node_announces() {
    let golden = golden();
    let cases = golden["sources"].as_array().unwrap();
    assert!(
        cases.len() >= 11,
        "the golden file has {} cases",
        cases.len()
    );
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let home = format!("/t/{}", case["home"].as_str().unwrap());
        let cwd = format!("/t/{}", case["cwd"].as_str().unwrap());
        let env = environment(case, &cwd, &home);
        let ws = workspace(&cwd);
        let files = scope(&env, &ws, &home, InstructionLookup::Node)
            .startup("linux")
            .await;
        let announced = instructions::announce(&[], &files, Reason::SessionStart);
        let expected_bytes = case["announcementBytes"].as_u64().unwrap() as usize;
        let Some((text, _)) = announced else {
            assert_eq!(expected_bytes, 0, "{name}: nothing announced");
            continue;
        };
        // Node's `section.content` has no `<system-reminder>` wrapper; the text here is the content.
        assert_eq!(text.len(), expected_bytes, "{name}: bytes");
        assert_eq!(
            sha256(&text),
            case["announcementSha256"].as_str().unwrap(),
            "{name}: text"
        );
        if let Some(expected) = case["announcement"].as_str() {
            assert_eq!(text, expected, "{name}");
        }
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let expected_paths: Vec<String> = case["announced"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| format!("/t/{}", file["path"].as_str().unwrap()))
            .collect();
        assert_eq!(paths, expected_paths, "{name}: files");
    }
}

fn all_sources_environment() -> MemoryEnvironment {
    MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file("/etc/zcode/AGENTS.md", "managed file")
        .with_file("/etc/zcode/.zcode/rules/m.md", "managed rule")
        .with_file("/Users/dev/.zcode/AGENTS.md", "user file")
        .with_file("/Users/dev/.zcode/rules/u.md", "user rule")
        .with_file("/w/proj/AGENTS.md", "project file @./inc.md")
        .with_file("/w/proj/inc.md", "included text")
        .with_file("/w/proj/AGENTS.local.md", "local file")
        .with_file("/w/proj/.zcode/AGENTS.md", "dot zcode file")
        .with_file("/w/proj/.zcode/rules/p.md", "project rule")
}

#[tokio::test]
async fn each_extra_source_is_absent_on_the_desktop_and_present_in_the_tui() {
    let env = all_sources_environment();
    let ws = workspace("/w/proj");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(
        summary(&desktop),
        [
            ("/Users/dev/.zcode/AGENTS.md", Kind::User),
            ("/w/proj/AGENTS.md", Kind::Project),
        ]
    );
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .startup("linux")
        .await;
    let paths: Vec<&str> = summary(&tui).into_iter().map(|(path, _)| path).collect();
    for source in [
        "/etc/zcode/AGENTS.md",
        "/etc/zcode/.zcode/rules/m.md",
        "/Users/dev/.zcode/rules/u.md",
        "/w/proj/AGENTS.local.md",
        "/w/proj/.zcode/AGENTS.md",
        "/w/proj/.zcode/rules/p.md",
        "/w/proj/inc.md",
    ] {
        assert!(paths.contains(&source), "the TUI lacks {source}: {paths:?}");
    }
}

#[tokio::test]
async fn the_project_file_is_raw_on_the_desktop_and_processed_in_the_tui() {
    let env = MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file(
            "/w/proj/AGENTS.md",
            "---\nglobs: [\"a\"]\n---\nbody\n<!--\nblock\n-->\n@./inc.md\n",
        )
        .with_file("/w/proj/inc.md", "included");
    let ws = workspace("/w/proj");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(desktop.len(), 1);
    assert_eq!(
        desktop[0].content,
        "---\nglobs: [\"a\"]\n---\nbody\n<!--\nblock\n-->\n@./inc.md"
    );
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .startup("linux")
        .await;
    assert_eq!(tui.len(), 2, "{:?}", summary(&tui));
    assert!(!tui[0].content.contains("<!--"));
}

#[tokio::test]
async fn the_tui_keeps_skipping_a_file_over_4_mib() {
    let big = "0123456\n".repeat(700_000);
    let env = MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file("/w/proj/AGENTS.md", &big);
    let ws = workspace("/w/proj");
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .startup("linux")
        .await;
    assert!(tui.is_empty());
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(desktop.len(), 1);
    assert!(
        desktop[0]
            .content
            .ends_with("\n\n[File truncated: AGENTS.md]")
    );
}

#[tokio::test]
async fn every_golden_nested_scenario_delivers_what_node_delivers() {
    let golden = golden();
    let cases = golden["nested"].as_array().unwrap();
    assert!(
        cases.len() >= 11,
        "the golden file has {} cases",
        cases.len()
    );
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let workspace_root = format!("/t/{}", case["workspace"].as_str().unwrap());
        let env = environment(case, &workspace_root, "/t/home");
        let ws = workspace(&workspace_root);
        let target = format!("/t/{}", case["touched"].as_str().unwrap());
        let found = scope(&env, &ws, "/t/home", InstructionLookup::Node)
            .nested("linux", &target, None)
            .await;
        let found: Vec<(String, String)> = found
            .iter()
            .map(|file| {
                let relative = file
                    .path
                    .strip_prefix(&format!("{workspace_root}/"))
                    .unwrap_or(&file.path)
                    .to_owned();
                (relative, file.content.clone())
            })
            .collect();
        let expected: Vec<(String, String)> = case["delivered"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| {
                (
                    file["path"].as_str().unwrap().to_owned(),
                    file["text"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(found, expected, "{name}");
    }
}

#[tokio::test]
async fn the_tui_nested_walk_keeps_the_local_file_the_rules_and_the_includes() {
    let env = MemoryEnvironment::new(facts("/w", "/Users/dev"))
        .with_file("/w/.git/HEAD", "ref")
        .with_file("/w/pkg/AGENTS.md", "pkg @./inc.md")
        .with_file("/w/pkg/inc.md", "included")
        .with_file("/w/pkg/AGENTS.local.md", "local")
        .with_file("/w/pkg/.zcode/rules/r.md", "rule");
    let ws = workspace("/w");
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .nested("linux", "/w/pkg/a.ts", None)
        .await;
    let paths: Vec<&str> = tui.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/w/pkg/AGENTS.md",
            "/w/pkg/inc.md",
            "/w/pkg/AGENTS.local.md",
            "/w/pkg/.zcode/rules/r.md"
        ]
    );
}

// ---- Every consumer reads the same set ---------------------------------------------------------------------------

fn flow_facts() -> EnvFacts {
    EnvFacts {
        cwd: EnvPath::new("/Users/dev/w"),
        platform: "linux".to_owned(),
        os_version: "Linux 6.8.0".to_owned(),
        shell: "bash".to_owned(),
        is_git_repo: true,
        home: Some(EnvPath::new("/Users/dev")),
        uid: None,
    }
}

fn flow_environment() -> MemoryEnvironment {
    MemoryEnvironment::new(flow_facts())
        .with_file("/Users/dev/w/.git/HEAD", "ref")
        .with_file("/etc/zcode/AGENTS.md", "managed file")
        .with_file("/Users/dev/.zcode/AGENTS.md", "user file")
        .with_file("/Users/dev/.zcode/rules/u.md", "user rule")
        .with_file("/Users/dev/w/AGENTS.md", "project file @docs/style.md")
        .with_file("/Users/dev/w/docs/style.md", "style guide")
        .with_file("/Users/dev/w/AGENTS.local.md", "local file")
        .with_file("/Users/dev/w/.zcode/rules/p.md", "project rule")
        .with_file("/Users/dev/w/src/AGENTS.md", "src file")
        .with_file("/Users/dev/w/src/AGENTS.local.md", "src local")
        .with_file("/Users/dev/w/src/.zcode/rules/r.md", "src rule")
        .with_git(GitStatus::Repository(GitSnapshot {
            branch: "main".to_owned(),
            default_branch: "main".to_owned(),
            status: String::new(),
            recent_commits: "abc1234 first".to_owned(),
            user_name: None,
        }))
}

fn flow_assembler(env: Arc<MemoryEnvironment>, lookup: InstructionLookup) -> PromptAssembler {
    let mut config = ContextConfig::new(Surface::Print);
    config.instruction_lookup = lookup;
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

fn flow_workspace() -> WorkspaceRef {
    WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new("/Users/dev/w"),
    }
}

fn flow_request() -> ContextRequest {
    ContextRequest {
        tool_names: vec!["Read".to_owned()],
        ..ContextRequest::new(
            SessionId::new("s"),
            flow_workspace(),
            QuerySource::MainThread,
            PermissionMode::Default,
            ModelSelection::new("p".to_owned(), rust_cli_base::models::GLM_5_3.to_owned()),
        )
    }
}

fn human() -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("prompt"),
        content: vec![ContentBlock::Text {
            text: "hi".to_owned(),
        }],
        origin: UserOrigin::Human,
    })
}

fn read_of_src() -> [Message; 2] {
    [
        Message::Assistant(AssistantMessage {
            id: MessageId::new("a1"),
            content: vec![ContentBlock::ToolUse {
                id: ToolUseId::new("t1"),
                name: "Read".to_owned(),
                input: json!({"file_path": "/Users/dev/w/src/main.rs"}),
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
            id: MessageId::new("r1"),
            content: vec![ContentBlock::ToolResult {
                tool_use_id: ToolUseId::new("t1"),
                content: vec![ToolResultContent::Text {
                    text: "fn main() {}".to_owned(),
                }],
                is_error: false,
            }],
            origin: UserOrigin::ToolResult {
                assistant: MessageId::new("a1"),
            },
        }),
    ]
}

fn paths_of(data: &Value) -> Vec<String> {
    data["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_owned())
        .collect()
}

async fn step(context: &PromptAssembler, history: &mut Vec<Message>) -> Vec<(String, Value)> {
    let built = context.step(flow_request(), history).await.unwrap();
    history.extend(built.attachments.iter().cloned().map(Message::Attachment));
    built
        .attachments
        .into_iter()
        .map(|item| (item.source, item.data))
        .collect()
}

fn announced_paths(items: &[(String, Value)]) -> Vec<String> {
    items
        .iter()
        .filter(|(source, _)| source == "instructions")
        .flat_map(|(_, data)| paths_of(data))
        .collect()
}

#[tokio::test]
async fn every_consumer_sees_the_same_two_files_on_the_desktop() {
    let expected = [
        "/Users/dev/.zcode/AGENTS.md".to_owned(),
        "/Users/dev/w/AGENTS.md".to_owned(),
    ];
    let env = Arc::new(flow_environment());
    let context = flow_assembler(env.clone(), InstructionLookup::Node);
    let mut history = vec![human()];

    // The first announcement.
    let first = step(&context, &mut history).await;
    assert_eq!(announced_paths(&first), expected);

    // `/context`.
    let analysis = context.analysis(&flow_request(), &history).await.unwrap();
    let listed: Vec<&str> = analysis
        .memory_files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(listed, expected);

    // An auxiliary (summary) request that has no announcement yet.
    let auxiliary = context
        .auxiliary_announcements(
            &ContextRequest {
                source: QuerySource::Compact,
                ..flow_request()
            },
            &[human()],
        )
        .await;
    let auxiliary: Vec<(String, Value)> = auxiliary
        .into_iter()
        .map(|item| (item.source, item.data))
        .collect();
    assert_eq!(announced_paths(&auxiliary), expected);

    // A cold resume reads again and announces only the difference: nothing, on an unchanged tree.
    let resumed = flow_assembler(env.clone(), InstructionLookup::Node);
    let again = step(&resumed, &mut history).await;
    assert_eq!(announced_paths(&again), Vec::<String>::new());
    // After an edit of the local file (not a source on the desktop) it is still nothing.
    env.set_file("/Users/dev/w/AGENTS.local.md", "edited local");
    env.set_file("/Users/dev/.zcode/rules/u.md", "edited rule");
    let resumed = flow_assembler(env.clone(), InstructionLookup::Node);
    assert_eq!(
        announced_paths(&step(&resumed, &mut history).await),
        Vec::<String>::new()
    );

    // The reread at a compaction boundary announces the same two files.
    let mut compacted = history.clone();
    compacted.push(Message::System(
        rust_cli_kernel_api::message::SystemMessage::CompactBoundary(CompactBoundary {
            id: MessageId::new("boundary"),
            trigger: CompactTrigger::Auto,
            pre_tokens: 1,
            summary: MessageId::new("summary"),
            preserved: None,
            discovered_tools: Vec::new(),
        }),
    ));
    let after = step(&context, &mut compacted).await;
    assert_eq!(announced_paths(&after), expected);

    // `/cd` into the project: the same two files, minus what is already announced.
    let announced_none = context
        .directory_rules(&SessionId::new("s2"), &flow_workspace(), &[])
        .await
        .unwrap();
    assert!(
        announced_none.contains("/Users/dev/w/AGENTS.md"),
        "{announced_none}"
    );
    for absent in [
        "AGENTS.local.md",
        "/.zcode/rules/",
        "/etc/zcode",
        "/Users/dev/w/docs/style.md",
        "/Users/dev/.zcode/rules",
    ] {
        assert!(
            !announced_none.contains(absent),
            "{absent}: {announced_none}"
        );
    }

    // A read in a subfolder brings that folder's AGENTS.md only.
    let mut nested_history = vec![human()];
    step(&context, &mut nested_history).await;
    nested_history.extend(read_of_src());
    let nested = step(&context, &mut nested_history).await;
    let texts: Vec<String> = nested
        .iter()
        .filter(|(source, _)| source == "nested_memory")
        .map(|(_, data)| data["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(texts, ["/Users/dev/w/src/AGENTS.md"]);
}

#[tokio::test]
async fn the_tui_announces_every_source_through_the_same_consumers() {
    let env = Arc::new(flow_environment());
    let context = flow_assembler(env, InstructionLookup::AllAncestors);
    let mut history = vec![human()];
    let first = step(&context, &mut history).await;
    let paths = announced_paths(&first);
    for source in [
        "/etc/zcode/AGENTS.md",
        "/Users/dev/.zcode/rules/u.md",
        "/Users/dev/w/AGENTS.local.md",
        "/Users/dev/w/.zcode/rules/p.md",
        "/Users/dev/w/docs/style.md",
    ] {
        assert!(
            paths.iter().any(|path| path == source),
            "{source}: {paths:?}"
        );
    }
    let analysis = context.analysis(&flow_request(), &history).await.unwrap();
    assert!(analysis.memory_files.len() >= paths.len());
}
