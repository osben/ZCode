use super::*;

/// The packaged Agent prompt still carries the line this module replaces; otherwise the
/// desktop would silently keep the background guidance.
#[test]
fn the_packaged_prompt_gets_nodes_foreground_guidance() {
    let definition = rust_cli_prompts::definition("Agent");
    assert!(
        definition
            .description
            .split('\n')
            .any(|line| line.starts_with(BACKGROUND_DEFAULT_LINE))
    );
    let desktop = description(&definition.description);
    assert!(desktop.contains(NODE_BACKGROUND_LINE));
    assert!(desktop.contains(NODE_CONTINUATION_LINE));
    assert!(!desktop.contains("run in the background by default"));
    assert!(!desktop.contains("agent's ID or name"));
    let schema = input_schema(&definition.schema);
    assert_eq!(
        schema["properties"]["run_in_background"]["description"],
        NODE_PARAMETER
    );
    assert_eq!(schema["properties"]["run_in_background"]["type"], "boolean");
}

#[test]
fn the_desktop_builtin_prompts_use_nodes_copy() {
    let definitions = crate::definitions::builtins();
    let general = definitions
        .iter()
        .find(|definition| definition.agent_type == GENERAL_PURPOSE)
        .unwrap();
    let general = built_in_prompt(&general.agent_type, &general.prompt);
    assert!(general.starts_with(NODE_GENERAL_PURPOSE_PREFIX));
    assert!(!general.contains("You are already the dedicated agent"));

    let explore = definitions
        .iter()
        .find(|definition| definition.agent_type == EXPLORE)
        .unwrap();
    let explore = built_in_prompt(&explore.agent_type, &explore.prompt);
    assert!(explore.starts_with(NODE_EXPLORE_PREFIX));
}
