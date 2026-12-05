//! Edge cases of the Node instruction file lookup (specs/fork-rust-agent-parity.md, "Project instruction file lookup on
//! the desktop app-server"): the filesystem root, errors that are not "missing", what marks a git root, and the nested
//! descendant walk.
use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::testing::MemoryEnvironment;

use crate::config::InstructionLookup;
use crate::rules::{Kind, Scope};
use crate::rules_lookup_tests::{facts, scope, summary, workspace};

#[tokio::test]
async fn the_posix_root_is_searched_when_there_is_no_git_root() {
    let env = MemoryEnvironment::new(facts("/a/b", "/Users/dev"))
        .with_file("/AGENTS.md", "root file")
        .with_file("/a/b/x", "");
    let ws = workspace("/a/b");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(summary(&desktop), [("/AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn the_root_is_not_searched_below_a_git_root() {
    let env = MemoryEnvironment::new(facts("/a/b", "/Users/dev"))
        .with_file("/AGENTS.md", "root file")
        .with_file("/a/.git/HEAD", "ref");
    let ws = workspace("/a/b");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert!(desktop.is_empty(), "{:?}", summary(&desktop));
}

#[tokio::test]
async fn the_root_is_searched_when_it_is_the_git_root() {
    let env = MemoryEnvironment::new(facts("/a/b", "/Users/dev"))
        .with_file("/AGENTS.md", "root file")
        .with_file("/.git/HEAD", "ref");
    let ws = workspace("/a/b");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(summary(&desktop), [("/AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn a_workspace_at_the_root_reads_the_root_file() {
    let env = MemoryEnvironment::new(facts("/", "/Users/dev")).with_file("/AGENTS.md", "root file");
    let ws = workspace("/");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(summary(&desktop), [("/AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn a_windows_drive_root_is_searched_like_the_posix_root() {
    let env = MemoryEnvironment::new(facts("C:\\proj\\src", "C:\\Users\\dev"))
        .with_file("C:\\AGENTS.md", "drive root file")
        .with_file("C:\\proj\\src\\x", "");
    let ws = workspace("C:\\proj\\src");
    let windows = |lookup| Scope {
        files: &env,
        workspace: &ws,
        style: PathStyle::Windows,
        cwd: "C:\\proj\\src".to_owned(),
        home: Some("C:\\Users\\dev".to_owned()),
        lookup,
    };
    let desktop = windows(InstructionLookup::Node).startup("windows").await;
    assert_eq!(summary(&desktop), [("C:\\AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn a_stat_error_that_is_not_missing_ends_the_search() {
    // Node `isInstructionFileCandidate`: any error other than ENOENT, EISDIR, ENOTDIR counts as a hit, so the parent's file
    // is not consulted. The file cannot be read, so nothing loads.
    let env = MemoryEnvironment::new(facts("/w/proj/src", "/Users/dev"))
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file("/w/proj/AGENTS.md", "parent")
        .with_stat_error("/w/proj/src/AGENTS.md");
    let ws = workspace("/w/proj/src");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert!(desktop.is_empty(), "{:?}", summary(&desktop));
    // The all-ancestors profile still loads the parent's file.
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .startup("linux")
        .await;
    assert_eq!(summary(&tui), [("/w/proj/AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn a_directory_named_agents_md_is_missing_not_a_hit() {
    let env = MemoryEnvironment::new(facts("/w/proj/src", "/Users/dev"))
        .with_file("/w/proj/.git/HEAD", "ref")
        .with_file("/w/proj/AGENTS.md", "parent")
        .with_file("/w/proj/src/AGENTS.md/inner", "x");
    let ws = workspace("/w/proj/src");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert_eq!(summary(&desktop), [("/w/proj/AGENTS.md", Kind::Project)]);
}

#[tokio::test]
async fn a_dot_git_of_any_kind_marks_the_git_root_on_the_desktop() {
    // Node `hasGitEntry` accepts any `.git` that stats; the worktree detection keeps its file-or-directory rule.
    let env = MemoryEnvironment::new(facts("/w/proj", "/Users/dev"))
        .with_file("/w/AGENTS.md", "stray")
        .with_special("/w/proj/.git")
        .with_file("/w/proj/x", "");
    let ws = workspace("/w/proj");
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .startup("linux")
        .await;
    assert!(desktop.is_empty(), "{:?}", summary(&desktop));
}

#[tokio::test]
async fn the_nested_walk_is_not_a_walk_of_rule_files_on_the_desktop() {
    let env = MemoryEnvironment::new(facts("/w", "/Users/dev"))
        .with_file("/w/src/AGENTS.md", "src")
        .with_file("/w/src/.zcode/AGENTS.md", "src dot zcode")
        .with_file("/w/src/ui/.zcode/AGENTS.md", "ui dot zcode");
    let ws = workspace("/w");
    let target = "/w/src/ui/button.tsx";
    // The desktop delivers a nested AGENTS.md with the tool result that touched the folder (`nested_node`).
    let desktop = scope(&env, &ws, "/Users/dev", InstructionLookup::Node)
        .nested("linux", target, None)
        .await;
    assert!(desktop.is_empty(), "{:?}", summary(&desktop));
    let tui = scope(&env, &ws, "/Users/dev", InstructionLookup::AllAncestors)
        .nested("linux", target, None)
        .await;
    assert_eq!(
        summary(&tui),
        [
            ("/w/src/AGENTS.md", Kind::Project),
            ("/w/src/.zcode/AGENTS.md", Kind::Project),
            ("/w/src/ui/.zcode/AGENTS.md", Kind::Project),
        ]
    );
}
