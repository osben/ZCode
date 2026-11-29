//! The permission matrix of Node's `memory-file-permission` (goldens from the real code,
//! `scripts/rust-cli/project-memory-write-goldens.ts`) plus the shapes Node's own test root cannot catch.

use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_kernel_api::permission::PermissionMode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::chain::Inner;
use crate::check::AskKind;
use crate::paths::PathContext;

const GOLDEN: &str = include_str!("../tests/golden/memory-file-permission.json");

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    tool: String,
    input: Value,
    root: Option<String>,
    cwd: String,
    #[serde(rename = "workspaceRoot")]
    workspace_root: String,
    targets: bool,
    overridden: std::collections::BTreeMap<String, bool>,
}

fn paths(cwd: &str, workspace: &str) -> PathContext {
    PathContext {
        cwd: cwd.to_owned(),
        roots: vec![workspace.to_owned()],
        home: None,
        style: PathStyle::Posix,
        internal: Vec::new(),
        plans: None,
    }
}

fn ask(kind: AskKind) -> Inner {
    Inner::Ask {
        message: "ask".to_owned(),
        kind,
        suggestions: Vec::new(),
        once: false,
        independent: false,
    }
}

/// The inner result Rust's chain gives for each of Node's base decisions. A hook ask has no inner form (the pipeline keeps it,
/// see the pipeline tests) and Node's plan deny is the plain ask of Rust's plan mode (the outer chain turns it into the deny).
fn inner_of(base: &str) -> Option<Inner> {
    Some(match base {
        "build ask" | "plan deny" => ask(AskKind::Other),
        "project ask rule" => ask(AskKind::Rule),
        "always ask" => ask(AskKind::Always),
        "yolo allow" => Inner::Allow {
            updated_input: None,
        },
        "project deny rule" | "auto deny" => Inner::Deny {
            message: "denied".to_owned(),
        },
        _ => return None,
    })
}

/// Cases where Rust follows the path the tool really writes (it trims a path argument, Node's rule does not), so the
/// rule never allows a path other than the one written. The Node result is listed in the spec (6.3).
const KNOWN_DIFFERENCES: &[&str] = &["leading space in the path", "trailing space in the path"];

#[test]
fn the_matrix_of_nodes_permission_tests_holds() {
    let golden: Golden = serde_json::from_str(GOLDEN).expect("golden");
    assert!(golden.cases.len() > 80);
    let mut checked = 0;
    for case in &golden.cases {
        if KNOWN_DIFFERENCES.contains(&case.name.as_str()) {
            continue;
        }
        let paths = paths(&case.cwd, &case.workspace_root);
        let target = case
            .root
            .as_deref()
            .filter(|root| !root.is_empty())
            .and_then(|root| classify(&case.tool, &case.input, root, &paths));
        assert_eq!(
            target.is_some_and(|target| target.inside),
            case.targets,
            "targets: {}",
            case.name
        );
        for (base, expected) in &case.overridden {
            let Some(result) = inner_of(base) else {
                continue;
            };
            let adjusted = adjust(result, target);
            assert_eq!(
                matches!(adjusted, Inner::Allow { .. }) && base != "yolo allow",
                *expected && base != "yolo allow",
                "{}: {base}",
                case.name
            );
            checked += 1;
        }
    }
    assert!(checked > 400, "{checked}");
}

#[test]
fn a_path_argument_is_resolved_as_the_tool_writes_it() {
    let paths = paths("/workspace", "/workspace");
    let root = "/storage/memories/projects/p-0123456789abcdef/memory";
    let leading = classify(
        "Write",
        &json!({"file_path": format!(" {root}/x.md")}),
        root,
        &paths,
    );
    assert_eq!(
        leading,
        Some(MemoryTarget {
            inside: true,
            safe: true
        })
    );
}

#[test]
fn a_dot_zcode_ancestor_of_the_root_is_not_a_sensitive_segment() {
    // Real roots live under `~/.zcode/cli/...` and `<workspace>/.zcode/agent-memory/...`: only the part below the root counts.
    let paths = paths("/workspace", "/workspace");
    for root in [
        "/home/u/.zcode/cli/memories/projects/p-0123456789abcdef/memory",
        "/workspace/.zcode/agent-memory/reviewer",
    ] {
        let target = classify(
            "Write",
            &json!({"file_path": format!("{root}/fact.md")}),
            root,
            &paths,
        );
        assert_eq!(
            target,
            Some(MemoryTarget {
                inside: true,
                safe: true
            }),
            "{root}"
        );
        let sensitive = classify(
            "Write",
            &json!({"file_path": format!("{root}/.zcode/fact.md")}),
            root,
            &paths,
        );
        assert_eq!(
            sensitive,
            Some(MemoryTarget {
                inside: true,
                safe: false
            }),
            "{root}"
        );
    }
}

#[test]
fn a_safety_ask_on_a_memory_file_is_answered_by_the_rule() {
    // The safety check of the file tools asks for any path with a `.zcode` ancestor; the rule answers it.
    let target = Some(MemoryTarget {
        inside: true,
        safe: true,
    });
    assert!(matches!(
        adjust(ask(AskKind::Safety), target),
        Inner::Allow { .. }
    ));
    assert!(matches!(
        adjust(ask(AskKind::Other), target),
        Inner::Allow { .. }
    ));
}

#[test]
fn a_rule_ask_an_always_ask_and_a_deny_are_kept() {
    let target = Some(MemoryTarget {
        inside: true,
        safe: true,
    });
    assert!(matches!(
        adjust(ask(AskKind::Rule), target),
        Inner::Ask {
            kind: AskKind::Rule,
            ..
        }
    ));
    assert!(matches!(
        adjust(ask(AskKind::Always), target),
        Inner::Ask {
            kind: AskKind::Always,
            ..
        }
    ));
    assert!(matches!(
        adjust(
            Inner::Deny {
                message: "no".to_owned()
            },
            target
        ),
        Inner::Deny { .. }
    ));
}

#[test]
fn an_unsafe_or_foreign_target_keeps_the_ask() {
    for target in [
        None,
        Some(MemoryTarget {
            inside: true,
            safe: false,
        }),
    ] {
        assert!(matches!(
            adjust(ask(AskKind::Other), target),
            Inner::Ask { .. }
        ));
    }
}

#[test]
fn sensitive_segments_are_compared_the_way_node_does() {
    for relative in [
        ".git/x.md",
        "a/hooks/x.md",
        ".GIT/x.md",
        ".git./x.md",
        ".git /x.md",
        ".git:stream/x.md",
        ".g\u{200c}it/x.md",
        "hoo\u{212a}s/x.md",
        ".fork_dream-journal/run.md",
        ".FORK_DREAM-JOURNAL/run.md",
        "a\\.git\\x.md",
        ".zcode/x.md",
        "Skills/x.md",
    ] {
        assert!(has_sensitive_segment(relative), "{relative}");
    }
    for relative in [
        "x.md",
        ".git-notes/x.md",
        "config.md",
        "a/skills.md",
        ".fork_dream-journal-old/x.md",
        ":git/x.md",
        "\u{130}ndex/x.md",
    ] {
        assert!(!has_sensitive_segment(relative), "{relative}");
    }
}

#[test]
fn containment_is_strict() {
    let style = PathStyle::Posix;
    let root = "/s/memory";
    assert_eq!(
        contained_relative(style, root, "/s/memory/a/b.md").as_deref(),
        Some("a/b.md")
    );
    assert_eq!(contained_relative(style, root, "/s/memory"), None);
    assert_eq!(contained_relative(style, root, "/s/memory/"), None);
    assert_eq!(
        contained_relative(style, root, "/s/memory-other/x.md"),
        None
    );
    assert_eq!(contained_relative(style, root, "/s/x.md"), None);
    assert_eq!(
        contained_relative(style, "/s/memory/", "/s/memory/x.md").as_deref(),
        Some("x.md")
    );
}

#[test]
fn the_rule_only_looks_at_write_and_edit() {
    let paths = paths("/workspace", "/workspace");
    let root = "/s/memory";
    for tool in ["Read", "NotebookEdit", "Bash", "Grep"] {
        assert_eq!(
            classify(tool, &json!({"file_path": "/s/memory/x.md"}), root, &paths),
            None,
            "{tool}"
        );
    }
    assert!(
        classify(
            "Edit",
            &json!({"file_path": "/s/memory/x.md"}),
            root,
            &paths
        )
        .is_some()
    );
    let _ = PermissionMode::Plan;
}
