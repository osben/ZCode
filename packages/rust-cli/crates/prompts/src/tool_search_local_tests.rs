//! The local mode's texts against the goldens generated from Node's real functions.

use serde_json::{Value, json};

use super::*;
use crate::definition;

fn golden() -> Value {
    serde_json::from_str(include_str!("../tests/golden/tool_search_local.json")).unwrap()
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn a_definition_renders_as_nodes_function_line() {
    let schema = json!({"type": "object", "properties": {"task_id": {"type": "string"}}});
    assert_eq!(
        function_definition("TaskStop", "Stop a task", &schema),
        golden()["definition"].as_str().unwrap()
    );
}

#[test]
fn the_loaded_and_already_loaded_reminders_match_node() {
    let golden = golden();
    assert_eq!(
        loaded_reminder(&names(&["TaskStop"])),
        golden["loadedOne"].as_str().unwrap()
    );
    assert_eq!(
        loaded_reminder(&names(&["TaskStop", "mcp__srv__a"])),
        golden["loadedMany"].as_str().unwrap()
    );
    assert_eq!(
        already_loaded_reminder(&names(&["TaskStop", "mcp__srv__a"])),
        golden["alreadyLoaded"].as_str().unwrap()
    );
}

#[test]
fn a_run_of_definitions_is_one_functions_block() {
    let block = functions_block(&names(&[
        "<function>a</function>",
        "<function>b</function>",
    ]));
    assert_eq!(
        block,
        "<functions>\n<function>a</function>\n<function>b</function>\n</functions>"
    );
}

/// The model-facing definitions are Node's, byte for byte.
#[test]
fn the_local_definitions_match_nodes_contracts() {
    let golden = golden();
    let local = definition("LocalToolSearch");
    assert_eq!(
        local.description,
        golden["localDescription"].as_str().unwrap()
    );
    assert_eq!(local.schema, golden["searchSchema"]);
    let call = definition("DeferredToolCall");
    assert_eq!(
        call.description,
        golden["deferredCallDescription"].as_str().unwrap()
    );
    assert_eq!(call.schema, golden["deferredCallSchema"]);
}

#[test]
fn both_names_are_the_search_tool() {
    assert!(is_search_name("ToolSearch"));
    assert!(is_search_name("LocalToolSearch"));
    assert!(!is_search_name("DeferredToolCall"));
}
