//! Project instruction file lookup on the desktop app-server (specs/fork-rust-agent-parity.md, "Project instruction file
//! lookup on the desktop app-server"). The Node lookup replays `tests/golden/instruction-lookup.json`, written by Node's
//! own `resolveContextSources` (`scripts/rust-cli/instruction-lookup-goldens.ts`); the all-ancestors profile (the TUI and
//! `-p`) keeps its behaviour.
use std::sync::Arc;

use rust_cli_kernel_api::env::{EnvFacts, EnvPath, WorkspaceRef};
use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::ids::{EnvironmentId, SessionId};
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::testing::{FixedClock, MemoryEnvironment, SequentialIds};
use serde_json::Value;

use crate::config::InstructionLookup;
use crate::rules::{Kind, RuleFile, Scope};
use crate::{ContextConfig, ContextPorts, NoListings, PromptAssembler, Surface};

pub(crate) fn facts(cwd: &str, home: &str) -> EnvFacts {
    EnvFacts {
        cwd: EnvPath::new(cwd),
        platform: "linux".to_owned(),
        os_version: String::new(),
        shell: "bash".to_owned(),
        is_git_repo: false,
        home: Some(EnvPath::new(home)),
        uid: None,
    }
}

pub(crate) fn workspace(cwd: &str) -> WorkspaceRef {
    WorkspaceRef {
        environment: EnvironmentId::new("local"),
        root: EnvPath::new(cwd),
    }
}

pub(crate) fn scope<'a>(
    env: &'a MemoryEnvironment,
    ws: &'a WorkspaceRef,
    home: &str,
    lookup: InstructionLookup,
) -> Scope<'a> {
    Scope {
        files: env,
        workspace: ws,
        style: PathStyle::Posix,
        cwd: ws.root.as_str().to_owned(),
        home: Some(home.to_owned()),
        lookup,
    }
}

/// The user file and the Project instruction files, in load order.
fn instruction_paths(files: &[RuleFile]) -> Vec<String> {
    files
        .iter()
        .filter(|file| matches!(file.kind, Kind::User | Kind::Project) && file.globs.is_none())
        .filter(|file| !file.path.contains("/rules/"))
        .map(|file| file.path.clone())
        .collect()
}

#[tokio::test]
async fn every_golden_scenario_picks_the_files_node_picked() {
    let golden: Value =
        serde_json::from_str(include_str!("../tests/golden/instruction-lookup.json")).unwrap();
    let cases = golden["cases"].as_array().unwrap();
    assert!(
        cases.len() >= 14,
        "the golden file has {} cases",
        cases.len()
    );
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let home = format!("/t/{}", case["home"].as_str().unwrap());
        let cwd = format!("/t/{}", case["cwd"].as_str().unwrap());
        let mut env = MemoryEnvironment::new(facts(&cwd, &home));
        for (path, content) in case["files"].as_object().unwrap() {
            env = env.with_file(&format!("/t/{path}"), content.as_str().unwrap());
        }
        for dir in case["git"].as_array().unwrap() {
            env = env.with_file(&format!("/t/{}/.git/HEAD", dir.as_str().unwrap()), "ref");
        }
        // Node lists an empty first match as a source; the Rust loader announces no empty file.
        let expected: Vec<String> = case["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|source| source["path"].as_str().unwrap())
            .filter(|path| !case["files"][*path].as_str().unwrap().is_empty())
            .map(|path| format!("/t/{path}"))
            .collect();
        let ws = workspace(&cwd);
        let files = scope(&env, &ws, &home, InstructionLookup::Node)
            .startup("linux")
            .await;
        assert_eq!(instruction_paths(&files), expected, "{name}");
    }
}

fn stray_parent_env() -> MemoryEnvironment {
    MemoryEnvironment::new(facts("/w/proj/src", "/Users/dev"))
        .with_file("/w/AGENTS.md", "stray")
        .with_file("/w/AGENTS.local.md", "stray local")
        .with_file("/w/.zcode/rules/stray.md", "stray rule")
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file("/w/proj/AGENTS.md", "project")
        .with_file("/w/proj/AGENTS.local.md", "project local")
        .with_file("/w/proj/.zcode/rules/p.md", "project rule")
}

pub(crate) fn summary(files: &[RuleFile]) -> Vec<(&str, Kind)> {
    files
        .iter()
        .map(|file| (file.path.as_str(), file.kind))
        .collect()
}

#[tokio::test]
async fn the_desktop_ignores_every_layer_above_the_git_root() {
    let env = stray_parent_env();
    let ws = workspace("/w/proj/src");
    let files = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(
        summary(&files),
        [
            ("/w/proj/AGENTS.md", Kind::Project),
            ("/w/proj/.zcode/rules/p.md", Kind::Project),
            ("/w/proj/AGENTS.local.md", Kind::Local),
        ]
    );
}

#[tokio::test]
async fn the_tui_and_print_profile_still_load_every_ancestor() {
    let env = stray_parent_env();
    let ws = workspace("/w/proj/src");
    let files = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .startup("linux")
        .await;
    assert_eq!(
        summary(&files),
        [
            ("/w/AGENTS.md", Kind::Project),
            ("/w/.zcode/rules/stray.md", Kind::Project),
            ("/w/AGENTS.local.md", Kind::Local),
            ("/w/proj/AGENTS.md", Kind::Project),
            ("/w/proj/.zcode/rules/p.md", Kind::Project),
            ("/w/proj/AGENTS.local.md", Kind::Local),
        ]
    );
}

#[tokio::test]
async fn only_agents_md_counts_on_the_desktop_and_a_nearer_dot_zcode_file_does_not_win() {
    let env = MemoryEnvironment::new(facts("/r/src", "/Users/dev"))
        .with_file("/r/.git/HEAD", "ref")
        .with_file("/r/AGENTS.md", "root")
        .with_file("/r/src/.zcode/AGENTS.md", "near");
    let ws = workspace("/r/src");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(summary(&desktop), [("/r/AGENTS.md", Kind::Project)]);
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .startup("linux")
        .await;
    assert_eq!(
        summary(&tui),
        [
            ("/r/AGENTS.md", Kind::Project),
            ("/r/src/.zcode/AGENTS.md", Kind::Project),
        ]
    );
}

#[tokio::test]
async fn a_git_file_marks_the_root_like_a_git_directory() {
    // A linked worktree and a submodule have a `.git` file (Node `hasGitEntry`).
    let env = MemoryEnvironment::new(facts("/w/tree", "/Users/dev"))
        .with_file("/w/AGENTS.md", "stray")
        .with_file("/w/tree/.git", "gitdir: /elsewhere")
        .with_file("/w/tree/AGENTS.md", "tree");
    let ws = workspace("/w/tree");
    let files = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(summary(&files), [("/w/tree/AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn directory_rules_follow_the_profile() {
    let env = MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
        .with_file("/w/AGENTS.md", "stray")
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file("/w/proj/AGENTS.md", "project");
    let ws = workspace("/w/proj");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .directory()
        .await;
    assert_eq!(summary(&desktop), [("/w/proj/AGENTS.md", Kind::Project)]);
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .directory()
        .await;
    assert_eq!(
        summary(&tui),
        [
            ("/w/AGENTS.md", Kind::Project),
            ("/w/proj/AGENTS.md", Kind::Project)
        ]
    );
}

#[tokio::test]
async fn nested_conditional_rules_above_the_git_root_do_not_match_on_the_desktop() {
    let env = MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
        .with_file(
            "/w/.zcode/rules/all.md",
            "---\npaths: \"**/*.rs\"\n---\nstray",
        )
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file(
            "/w/proj/.zcode/rules/rs.md",
            "---\npaths: \"**/*.rs\"\n---\nproject",
        );
    let ws = workspace("/w/proj");
    let target = "/w/proj/src/main.rs";
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .nested("linux", target, None)
        .await;
    assert_eq!(
        summary(&desktop),
        [("/w/proj/.zcode/rules/rs.md", Kind::Project)]
    );
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .nested("linux", target, None)
        .await;
    assert_eq!(
        summary(&tui),
        [
            ("/w/.zcode/rules/all.md", Kind::Project),
            ("/w/proj/.zcode/rules/rs.md", Kind::Project),
        ]
    );
}

fn assembler(lookup: InstructionLookup) -> PromptAssembler {
    let env = Arc::new(
        MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
            .with_file("/w/AGENTS.md", "stray")
            .with_file("/w/proj/.git/HEAD", "ref")
            .with_file("/w/proj/AGENTS.md", "project"),
    );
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

/// The assembler reads the profile from its config, so `/cd` into the project announces the same set the startup load
/// does (the public path every runtime consumer takes).
#[tokio::test]
async fn the_assembler_applies_the_configured_profile_to_directory_rules() {
    let history: Vec<Message> = Vec::new();
    let session = SessionId::new("s1");
    let ws = workspace("/w/proj");
    let desktop = assembler(InstructionLookup::Node)
        .directory_rules(&session, &ws, &history)
        .await
        .unwrap();
    assert!(desktop.contains("/w/proj/AGENTS.md"), "{desktop}");
    assert!(!desktop.contains("/w/AGENTS.md"), "{desktop}");
    let tui = assembler(InstructionLookup::AllAncestors)
        .directory_rules(&session, &ws, &history)
        .await
        .unwrap();
    assert!(tui.contains("/w/AGENTS.md"), "{tui}");
    assert!(tui.contains("/w/proj/AGENTS.md"), "{tui}");
}
