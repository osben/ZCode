//! Fork: the memory file allow rule inside the decision chain (specs/fork-rust-project-memory.md, section 1.4 and 6.3):
//! precedence over the mode's ask, the plan mode, the safety check of a `.zcode` ancestor; deny, ask rules, always-ask and
//! auto mode are kept; the hook allow path (`check_rules`) and the `updatedInput` recheck.

use rust_cli_kernel_api::memory_files::MemoryFileRootTable;

use super::*;

/// A real root lives under `~/.zcode`, which the file tools' safety check asks about.
const ROOT: &str = "/home/u/.zcode/cli/memories/projects/p-0123456789abcdef/memory";
const CHILD_ROOT: &str = "/w/.zcode/agent-memory/reviewer";

fn gate_with(rules: PermissionRules) -> (PolicyGate, Arc<MemoryFileRootTable>) {
    let table = Arc::new(MemoryFileRootTable::new());
    table.set(&SessionId::new("s1"), std::path::PathBuf::from(ROOT));
    let gate = PolicyGate::new(rules)
        .with_node_plan_mode(true)
        .with_memory_roots(table.clone());
    (gate, table)
}

fn write(path: &str) -> Value {
    json!({"file_path": path, "content": "x"})
}

async fn write_decision(gate: &PolicyGate, mode: PermissionMode, path: &str) -> PermissionDecision {
    decide(gate, mode, "Write", write(path)).await
}

fn asked(decision: &PermissionDecision) -> bool {
    matches!(decision, PermissionDecision::Ask { .. })
}

fn denied(decision: &PermissionDecision) -> bool {
    matches!(decision, PermissionDecision::Deny { .. })
}

#[tokio::test]
async fn a_markdown_file_in_the_root_is_allowed_where_the_mode_asks() {
    let (gate, _) = gate_with(PermissionRules::default());
    let path = format!("{ROOT}/user-preference.md");
    for mode in [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::DontAsk,
        PermissionMode::Guarded,
    ] {
        assert_eq!(
            write_decision(&gate, mode, &path).await,
            allow(),
            "{mode:?}"
        );
    }
    let nested = format!("{ROOT}/nested/project-context.md");
    assert_eq!(
        decide(&gate, PermissionMode::Default, "Edit", write(&nested)).await,
        allow()
    );
}

#[tokio::test]
async fn without_the_rule_the_same_write_asks() {
    let gate = PolicyGate::new(PermissionRules::default()).with_node_plan_mode(true);
    let path = format!("{ROOT}/user-preference.md");
    assert!(asked(
        &write_decision(&gate, PermissionMode::Default, &path).await
    ));
    // A session with no registered root has none either.
    let (gate, _) = gate_with(PermissionRules::default());
    let other = decide(
        &gate,
        PermissionMode::Default,
        "Write",
        write("/w/notes.md"),
    )
    .await;
    assert!(asked(&other));
}

#[tokio::test]
async fn plan_mode_allows_a_memory_file_and_denies_the_rest() {
    let (gate, _) = gate_with(PermissionRules::default());
    let path = format!("{ROOT}/user-preference.md");
    assert_eq!(
        write_decision(&gate, PermissionMode::Plan, &path).await,
        allow()
    );
    assert_eq!(
        write_decision(&gate, PermissionMode::Plan, "/w/notes.md").await,
        deny(texts::PLAN_MODE_READ_ONLY)
    );
    let sensitive = format!("{ROOT}/skills/fact.md");
    assert_eq!(
        write_decision(&gate, PermissionMode::Plan, &sensitive).await,
        deny(texts::PLAN_MODE_READ_ONLY)
    );
}

#[tokio::test]
async fn upper_case_extension_other_names_and_sensitive_segments_keep_the_ask() {
    let (gate, _) = gate_with(PermissionRules::default());
    for path in [
        format!("{ROOT}/fact.MD"),
        format!("{ROOT}/fact.txt"),
        format!("{ROOT}-other/fact.md"),
        format!("{ROOT}/../fact.md"),
        format!("{ROOT}/skills/fact.md"),
        format!("{ROOT}/.fork_dream-journal/run.md"),
        format!("{ROOT}/.git./fact.md"),
        format!("{ROOT}/hoo\u{212a}s/fact.md"),
        ROOT.to_owned(),
    ] {
        assert!(
            asked(&write_decision(&gate, PermissionMode::Default, &path).await),
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_rule_keeps_denies_ask_rules_and_always_asks() {
    let path = format!("{ROOT}/fact.md");
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Deny, "Write")]));
    assert!(denied(
        &write_decision(&gate, PermissionMode::Default, &path).await
    ));
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Deny, "Edit(//home/u/**)")]));
    assert!(denied(
        &write_decision(&gate, PermissionMode::Default, &path).await
    ));
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Ask, "Write")]));
    assert!(asked(
        &write_decision(&gate, PermissionMode::Default, &path).await
    ));
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Ask, "Edit(//home/u/**)")]));
    assert!(asked(
        &write_decision(&gate, PermissionMode::Default, &path).await
    ));
    // A deny rule beats the rule in plan mode as well: only the plan mode denial is replaced.
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Deny, "Write")]));
    assert!(denied(
        &write_decision(&gate, PermissionMode::Plan, &path).await
    ));
}

#[tokio::test]
async fn auto_mode_denies_everything_and_the_rule_stays_out() {
    let (gate, _) = gate_with(PermissionRules::default());
    let path = format!("{ROOT}/fact.md");
    let mut in_auto = context(PermissionMode::Auto);
    in_auto.base_mode = PermissionMode::Auto;
    let decision = gate
        .decide(
            &Named("Write", PermissionDecision::Passthrough),
            &write(&path),
            &in_auto,
        )
        .await;
    assert!(!matches!(decision, PermissionDecision::Allow { .. }));
}

#[tokio::test]
async fn a_child_has_its_own_root_and_never_the_parents() {
    let (gate, table) = gate_with(PermissionRules::default());
    let child = SessionId::new("sess_subagent_agent_1");
    table.set(&child, std::path::PathBuf::from(CHILD_ROOT));
    let mut as_child = context(PermissionMode::Default);
    as_child.session = child;
    let tool = Named("Write", PermissionDecision::Passthrough);
    let own = gate
        .decide(&tool, &write(&format!("{CHILD_ROOT}/pref.md")), &as_child)
        .await;
    assert_eq!(own, allow());
    let parents = gate
        .decide(&tool, &write(&format!("{ROOT}/fact.md")), &as_child)
        .await;
    assert!(asked(&parents));
}

#[tokio::test]
async fn a_call_on_an_extra_machine_is_not_a_memory_write() {
    let (gate, _) = gate_with(PermissionRules::default());
    let path = format!("{ROOT}/fact.md");
    let mut remote = context(PermissionMode::Default);
    remote.machine = rust_cli_kernel_api::testing::unsupported_machine()
        .named(rust_cli_kernel_api::ids::MachineName::new("dev-a"));
    let decision = gate
        .decide(
            &Named("Write", PermissionDecision::Passthrough),
            &write(&path),
            &remote,
        )
        .await;
    assert!(asked(&decision));
}

#[tokio::test]
async fn the_hook_allow_path_does_not_stop_at_the_safety_ask_of_a_memory_file() {
    let (gate, _) = gate_with(PermissionRules::default());
    let tool = Named("Write", PermissionDecision::Passthrough);
    let context = context(PermissionMode::Default);
    // The root has a `.zcode` ancestor: the safety check of the file tools would ask.
    let safe = gate
        .check_rules(&tool, &write(&format!("{ROOT}/fact.md")), &context)
        .await;
    assert_eq!(safe, None);
    let sensitive = gate
        .check_rules(&tool, &write(&format!("{ROOT}/skills/fact.md")), &context)
        .await;
    assert!(matches!(sensitive, Some(PermissionDecision::Ask { .. })));
}

#[tokio::test]
async fn the_recheck_of_a_hook_rewritten_input_follows_nodes_conditions() {
    let tool = Named("Write", PermissionDecision::Passthrough);
    let context = context(PermissionMode::Default);
    let (gate, _) = gate_with(PermissionRules::default());
    // A safe memory target and an ordinary file: nothing to ask again.
    assert_eq!(
        gate.recheck_updated_input(&tool, &write(&format!("{ROOT}/fact.md")), &context)
            .await,
        None
    );
    assert_eq!(
        gate.recheck_updated_input(&tool, &write("/w/notes.md"), &context)
            .await,
        None
    );
    // Anything under the root that the rule does not allow is asked about again.
    for path in [
        format!("{ROOT}/skills/fact.md"),
        format!("{ROOT}/fact.MD"),
        format!("{ROOT}/fact.txt"),
    ] {
        assert!(
            matches!(
                gate.recheck_updated_input(&tool, &write(&path), &context)
                    .await,
                Some(PermissionDecision::Ask { .. })
            ),
            "{path}"
        );
    }
    // A deny is a deny, and an ask rule asks again.
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Deny, "Edit(//w/**)")]));
    assert!(matches!(
        gate.recheck_updated_input(&tool, &write("/w/notes.md"), &context)
            .await,
        Some(PermissionDecision::Deny { .. })
    ));
    let (gate, _) = gate_with(rules(&[(RuleBehavior::Ask, "Edit(//w/**)")]));
    assert!(matches!(
        gate.recheck_updated_input(&tool, &write("/w/notes.md"), &context)
            .await,
        Some(PermissionDecision::Ask { .. })
    ));
}
