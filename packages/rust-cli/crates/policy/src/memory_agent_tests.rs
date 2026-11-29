use serde::Deserialize;
use serde_json::Value;

use super::*;

#[derive(Deserialize)]
struct Golden {
    root: String,
    #[serde(rename = "workingDirectory")]
    working_directory: String,
    catalog: Vec<Tool>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Tool {
    name: String,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    tool: String,
    input: Value,
    expected: Expected,
}

#[derive(Deserialize)]
struct Expected {
    allowed: bool,
    reason: Option<String>,
}

fn golden() -> Golden {
    serde_json::from_str(include_str!("../tests/golden/memory-agent-policy.json"))
        .expect("the policy golden parses")
}

#[cfg(unix)]
#[test]
fn every_call_gets_nodes_verdict_and_text() {
    let golden = golden();
    let scope = AgentScope {
        root: &golden.root,
        working_directory: &golden.working_directory,
    };
    let mut mismatches = Vec::new();
    for case in &golden.cases {
        let known = golden.catalog.iter().any(|tool| tool.name == case.tool);
        let verdict = evaluate_agent_call(&case.tool, &case.input, known, &scope);
        let expected = if case.expected.allowed {
            Verdict::Allowed
        } else {
            Verdict::Denied(case.expected.reason.clone().expect("a deny has a reason"))
        };
        if verdict != expected {
            mismatches.push(format!("{}: {verdict:?}, Node {expected:?}", case.name));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn the_two_deny_texts_and_the_catalog_miss_are_fixed() {
    let scope = AgentScope {
        root: "/m",
        working_directory: "/w",
    };
    let input = serde_json::json!({});
    assert_eq!(
        evaluate_agent_call("Agent", &input, true, &scope),
        Verdict::Denied(
            "only Read, Grep, Glob, read-only Bash, and Edit/Write within /m are allowed"
                .to_owned()
        )
    );
    assert_eq!(
        evaluate_agent_call("Bash", &input, true, &scope),
        Verdict::Denied("Only read-only shell commands and rm with all paths inside /m are permitted in this context (ls, find, grep, cat, stat, wc, head, tail, and similar)".to_owned())
    );
    assert_eq!(
        evaluate_agent_call("Nope", &input, false, &scope),
        Verdict::Denied(
            "<tool_use_error>Error: No such tool available: Nope</tool_use_error>".to_owned()
        )
    );
}
