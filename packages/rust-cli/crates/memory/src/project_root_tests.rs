//! The Node project memory root (specs/fork-rust-project-memory.md section 1.2): every input of the golden file
//! `tests/golden/project-root.json`, written by Node's own `resolveProjectMemoryRoot`
//! (`scripts/rust-cli/project-memory-root-goldens.ts`).
use std::path::Path;

use serde_json::Value;

use super::ProjectMemoryRoot;

#[test]
fn every_golden_input_gets_the_root_node_computed() {
    let golden: Value =
        serde_json::from_str(include_str!("../tests/golden/project-root.json")).unwrap();
    let cases = golden["cases"].as_array().unwrap();
    assert!(
        cases.len() >= 25,
        "the golden file has {} cases",
        cases.len()
    );
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let root = ProjectMemoryRoot::resolve(
            Path::new(case["cliStorageRoot"].as_str().unwrap()),
            case["workspaceIdentity"].as_str(),
            case["workspacePath"].as_str().unwrap(),
            case["platform"] == "win32",
        );
        assert_eq!(
            root.dir().to_str().unwrap(),
            case["root"].as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn the_key_is_slug_dash_hash16() {
    let root = ProjectMemoryRoot::resolve(Path::new("/c"), None, "/Users/dev/My Project", false);
    assert_eq!(root.key(), "my-project-d1a4e7359d303977");
    assert_eq!(
        root.dir(),
        Path::new("/c/memories/projects/my-project-d1a4e7359d303977/memory")
    );
}

/// Workspace keys are absolute; a relative path is taken from the filesystem root, never from the process directory.
#[test]
fn a_relative_path_resolves_from_the_filesystem_root() {
    let relative = ProjectMemoryRoot::resolve(Path::new("/c"), None, "some/dir", false);
    let absolute = ProjectMemoryRoot::resolve(Path::new("/c"), None, "/some/dir", false);
    assert_eq!(relative, absolute);
}
