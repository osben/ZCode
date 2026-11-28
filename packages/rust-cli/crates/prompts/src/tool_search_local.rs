//! Fork (specs/fork-rust-tool-search-mode.md): the texts of Node's local tool-search mode, generated from Node's real code
//! (`tool/search/local-projection.ts`, `description.ts`); the goldens are in `tests/golden/tool_search_local.json`.

use serde_json::{Value, json};

/// The search tool's two names (Node `TOOL_SEARCH_NAME`, `LOCAL_TOOL_SEARCH_NAME`).
const TOOL_SEARCH_NAMES: [&str; 2] = ["ToolSearch", "LocalToolSearch"];

/// One definition as the local projection renders it: `<function>{"description","name","parameters"}</function>`
/// (Node `createLocalToolDefinitionRenderer`). A tool without a description renders an empty one.
pub fn function_definition(name: &str, description: &str, schema: &Value) -> String {
    let body = json!({"description": description, "name": name, "parameters": schema});
    format!("<function>{body}</function>")
}

/// The block a run of references expands into.
pub fn functions_block(definitions: &[String]) -> String {
    format!("<functions>\n{}\n</functions>", definitions.join("\n"))
}

fn reminder(text: &str) -> String {
    format!("<system-reminder>\n{text}\n</system-reminder>")
}

/// Node `localToolsLoadedReminder`: the first load of deferred tools in a result.
pub fn loaded_reminder(names: &[String]) -> String {
    let action = if names.len() == 1 {
        "Call it now"
    } else {
        "Call them now"
    };
    reminder(&format!(
        "Loaded: {}. {action} with DeferredToolCall {{\"name\":\"<tool name>\",\"input\":{{...}}}}, using the exact tool name and filling input according to its schema above. No additional LocalToolSearch is needed before calling these tools.",
        names.join(", ")
    ))
}

/// Node `localToolsAlreadyLoadedReminder`: a search result that names tools the model has already seen.
pub fn already_loaded_reminder(names: &[String]) -> String {
    reminder(&format!(
        "Tool definitions already available in this conversation: {}. Use DeferredToolCall with {{name, input}} to execute these tools. Searching again does not execute them.",
        names.join(", ")
    ))
}

/// Whether `name` is the search tool under either of its names (Node `isToolSearchName`).
pub fn is_search_name(name: &str) -> bool {
    TOOL_SEARCH_NAMES.contains(&name)
}

#[cfg(test)]
#[path = "tool_search_local_tests.rs"]
mod tests;
