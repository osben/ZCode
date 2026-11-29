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

/// A request must not hang on a hostile or huge MEMORY.md: the regexes of the lexer are backtracking ones. Each shape is
/// formatted under a time limit (a generous one, since the test build is unoptimized).
mod bounded {
    use std::time::Duration;

    use super::format_project_memory_index;

    const LIMIT: Duration = Duration::from_secs(20);

    /// The work runs on its own thread, so a hang fails the test after the limit instead of hanging it.
    fn within(name: &str, input: &str) {
        let input = input.to_owned();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = format_project_memory_index(&input);
            let _ = done.send(());
        });
        assert!(
            finished.recv_timeout(LIMIT).is_ok(),
            "{name} did not finish within {LIMIT:?}"
        );
    }

    #[test]
    fn a_large_index_with_comments_between_entries() {
        let mut text = String::new();
        for n in 0..40_000 {
            text.push_str(&format!("- [Entry {n}](entry-{n}.md) - a hook line\n"));
            if n % 7 == 0 {
                text.push_str("<!-- note -->\n");
            }
        }
        within("40k entries", &text);
    }

    #[test]
    fn deep_nesting() {
        within(
            "nested quotes",
            &format!("{}x <!-- c -->\n", "> ".repeat(2_000)),
        );
        let mut lists = String::new();
        for depth in 0..300 {
            lists.push_str(&format!("{}- item\n", "  ".repeat(depth)));
        }
        lists.push_str("<!-- c -->\n");
        within("nested lists", &lists);
        within(
            "alternating",
            &"> - > - > - item <!-- c -->\n".repeat(2_000),
        );
    }

    /// Past the nesting limit the lexer gives up and the text is left as it is, comments included.
    #[test]
    fn nesting_past_the_limit_leaves_the_text_unstripped() {
        let deep = format!("{}x\n\n<!-- c -->\n", "> ".repeat(100));
        assert!(format_project_memory_index(&deep).contains("<!-- c -->"));
        let shallow = format!("{}x\n\n<!-- c -->\n", "> ".repeat(3));
        assert!(!format_project_memory_index(&shallow).contains("<!-- c -->"));
    }

    #[test]
    fn pathological_runs() {
        within(
            "one long line",
            &format!("{} <!-- c -->", "a".repeat(2_000_000)),
        );
        within("unclosed comments", &"<!-- ".repeat(200_000));
        within("brackets", &format!("{}\n<!-- c -->", "[".repeat(100_000)));
        within(
            "definitions",
            &format!("{}<!-- c -->\n", "[a]: b\n".repeat(50_000)),
        );
        within(
            "html tags",
            &format!("{}\n<!-- c -->", "<div ".repeat(50_000)),
        );
        within("backticks", &format!("{}\n<!-- c -->", "`".repeat(200_000)));
        within(
            "blank lines",
            &format!("a\n{}<!-- c -->", "\n \n".repeat(100_000)),
        );
    }
}
