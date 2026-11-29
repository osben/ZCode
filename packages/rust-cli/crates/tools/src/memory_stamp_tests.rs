//! The `originSessionId` stamp against Node's real code (`scripts/rust-cli/project-memory-write-goldens.ts`): named files and a
//! seeded corpus of 400 generated front matters.

use rust_cli_kernel_api::env_files::PathStyle;
use serde::Deserialize;

use super::*;

const GOLDEN: &str = include_str!("../tests/golden/memory-stamp.json");

#[derive(Deserialize)]
struct Golden {
    yaml: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    shape: String,
    content: String,
    #[serde(rename = "filePath")]
    file_path: String,
    root: String,
    #[serde(rename = "sessionId")]
    session_id: String,
    expected: String,
    /// Node cut a pair in two: no expected text exists, and the file must stay untouched.
    #[serde(default, rename = "loneSurrogate")]
    lone_surrogate: bool,
}

fn run(case: &Case) -> String {
    stamp(
        &case.content,
        &case.file_path,
        Some(&case.root),
        &case.session_id,
        PathStyle::Posix,
    )
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("golden")
}

#[test]
fn the_golden_comes_from_the_yaml_version_node_ships() {
    assert_eq!(golden().yaml, "2.9.1");
}

#[test]
fn every_model_shape_is_byte_equal_to_node() {
    let golden = golden();
    let mut checked = 0;
    let mut stamped = 0;
    let mut failures = Vec::new();
    for case in golden.cases.iter().filter(|case| case.shape == "model") {
        let got = run(case);
        checked += 1;
        if case.expected != case.content {
            stamped += 1;
        }
        if got != case.expected {
            failures.push(format!(
                "{}\n  input:    {:?}\n  expected: {:?}\n  got:      {:?}",
                case.name, case.content, case.expected, got
            ));
        }
    }
    assert!(checked > 200 && stamped > 150, "{checked} {stamped}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// An exotic shape is either stamped exactly as Node does or written untouched (the documented divergence of spec 6.3). It
/// is never stamped differently.
#[test]
fn an_exotic_shape_is_exact_or_untouched() {
    let golden = golden();
    let mut exact = 0;
    let mut untouched = 0;
    let mut failures = Vec::new();
    for case in golden.cases.iter().filter(|case| case.shape == "exotic") {
        let got = run(case);
        if got == case.expected && !case.lone_surrogate {
            exact += 1;
        } else if got == case.content {
            untouched += 1;
        } else {
            failures.push(format!(
                "{}\n  input:    {:?}\n  expected: {:?}\n  got:      {:?}",
                case.name, case.content, case.expected, got
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(exact > 250 && untouched > 5, "{exact} {untouched}");
}

/// A fold inside a surrogate pair cannot be written as a Rust string, so the stamp is declined rather than written differently.
#[test]
fn a_fold_inside_a_surrogate_pair_declines_the_stamp() {
    let emoji = "\u{1F600}".repeat(80);
    let content =
        format!("---\nname: a\ndescription: \"{emoji}\"\nmetadata:\n  type: user\n---\nbody");
    let got = stamp(
        &content,
        "/s/memory/x.md",
        Some("/s/memory"),
        "sess_1",
        PathStyle::Posix,
    );
    assert_eq!(got, content);
}

#[test]
fn a_file_outside_the_root_or_not_lower_case_markdown_is_never_touched() {
    let content = "---\nname: a\nmetadata:\n  type: user\n---\nbody";
    let root = "/s/memory";
    for path in [
        "/s/other/x.md",
        "/s/memory/x.MD",
        "/s/memory/x.txt",
        "/s/memory",
    ] {
        assert_eq!(
            stamp(content, path, Some(root), "sess_1", PathStyle::Posix),
            content,
            "{path}"
        );
    }
    assert_eq!(
        stamp(content, "/s/memory/x.md", None, "sess_1", PathStyle::Posix),
        content
    );
}
