//! Node's risk levels and scopes of the hook inputs (specs/fork-rust-hook-node-fields.md).

use super::{declared_scope, permission_scope, risk_level};
use crate::tool_names as names;

#[test]
fn builtin_tools_carry_the_levels_of_node_s_handlers() {
    for (name, risk, scope) in [
        (names::BASH, "high", Some("system")),
        (names::READ, "low", Some("none")),
        (names::EDIT, "medium", Some("workspace")),
        (names::WRITE, "medium", Some("workspace")),
        (names::WAIT_FOR_MCP_SERVERS, "low", Some("none")),
        (names::WEB_FETCH, "medium", Some("network")),
        (names::WEB_SEARCH, "low", Some("network")),
        (names::AGENT, "low", Some("session")),
        (names::CRON_CREATE, "medium", Some("workspace")),
        (names::CRON_LIST, "low", Some("none")),
        (names::CRON_PAUSE_SELF, "low", Some("workspace")),
        (names::ASK_USER_QUESTION, "low", Some("userInteraction")),
        (names::EXIT_PLAN_MODE, "low", Some("session")),
    ] {
        assert_eq!(risk_level(name, false, false), risk, "{name}");
        assert_eq!(declared_scope(name), scope, "{name}");
    }
}

#[test]
fn an_mcp_tool_follows_the_annotation_rule_and_node_repl_js_is_system() {
    assert_eq!(risk_level("mcp__a__b", false, false), "medium");
    assert_eq!(risk_level("mcp__a__b", true, false), "low");
    assert_eq!(risk_level("mcp__a__b", true, true), "high");
    assert_eq!(declared_scope("mcp__a__b"), Some("network"));
    assert_eq!(risk_level("mcp__node_repl__js", false, false), "high");
    assert_eq!(declared_scope("mcp__node_repl__js"), Some("system"));
}

#[test]
fn a_rust_only_name_takes_the_name_based_fallbacks_of_nodes_permission_service() {
    // Node's fallbacks key on the name, never on the call's read-only flag.
    assert_eq!(risk_level("Unknown", true, false), "medium");
    assert_eq!(risk_level("Unknown", false, false), "medium");
    assert_eq!(declared_scope("Unknown"), None);
    assert_eq!(permission_scope("Unknown"), "workspace");
    // A name of Node's read-only list without a handler row would be low and none.
    assert_eq!(risk_level("TodoRead", false, false), "low");
    assert_eq!(permission_scope("TodoRead"), "none");
    assert_eq!(permission_scope(names::BASH), "system");
}
