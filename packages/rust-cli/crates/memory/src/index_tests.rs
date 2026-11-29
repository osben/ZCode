//! Node's MEMORY.md index formatter (specs/fork-rust-project-memory.md section 1.2): every input of the golden files
//! written by Node's own `formatProjectMemoryIndexContent` (`scripts/rust-cli/project-memory-prompt-goldens.ts`).

use serde_json::Value;

use super::format_project_memory_index;

fn golden(text: &str) -> Vec<Value> {
    let parsed: Value = serde_json::from_str(text).unwrap();
    parsed["cases"].as_array().unwrap().clone()
}

#[test]
fn every_format_case_gets_the_text_node_computed() {
    let cases = golden(include_str!("../tests/golden/index-format.json"));
    assert!(
        cases.len() >= 75,
        "the golden file has {} cases",
        cases.len()
    );
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        assert_eq!(
            format_project_memory_index(input),
            case["formatted"].as_str().unwrap(),
            "{name}"
        );
    }
}

/// The differential corpus: seeded random mixes of block shapes next to comments, each formatted by Node's `marked`
/// lexer. The Rust block scanner must keep or drop exactly the same text.
#[test]
fn the_comment_stripper_agrees_with_marked_on_the_corpus() {
    let cases = golden(include_str!("../tests/golden/index-corpus.json"));
    assert!(cases.len() >= 700, "the corpus has {} cases", cases.len());
    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let input = case["input"].as_str().unwrap();
        let expected = case["formatted"].as_str().unwrap();
        let actual = format_project_memory_index(input);
        if actual != expected {
            failures.push(format!(
                "case {index}\n input: {input:?}\n node:  {expected:?}\n rust:  {actual:?}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} differ\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn an_empty_or_blank_index_formats_to_nothing() {
    assert_eq!(format_project_memory_index(""), "");
    assert_eq!(format_project_memory_index(" \n\t\n"), "");
    assert_eq!(format_project_memory_index("<!-- only -->\n"), "");
}
