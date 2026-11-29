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

/// Node's permission matrix (goldens from the real code) through the real decision chain: each Node base decision is produced
/// by the gate itself, in the mode or with the rule or tool answer that gives it, then the memory rule decides.
#[tokio::test]
async fn nodes_matrix_runs_through_the_real_decision_chain() {
    const GOLDEN: &str = include_str!("../tests/golden/memory-file-permission.json");
    // Rust trims a path argument (spec 6.3, known difference 2).
    const SKIPPED: &[&str] = &["leading space in the path", "trailing space in the path"];
    let golden: Value = serde_json::from_str(GOLDEN).expect("golden");
    let always = PermissionDecision::Ask {
        message: "always".to_owned(),
        suggestions: Vec::new(),
        once: false,
        independent: false,
        always_ask: true,
    };
    let mut checked = 0;
    for case in golden["cases"].as_array().expect("cases") {
        let tool = match case["tool"].as_str().expect("tool") {
            "Write" => "Write",
            "Edit" => "Edit",
            _ => continue,
        };
        let name = case["name"].as_str().expect("name");
        let Some(root) = case["root"].as_str().filter(|root| !root.is_empty()) else {
            continue;
        };
        // The gate reads the working directory from the session's shell, which a test machine does not have.
        if case["cwd"] != case["workspaceRoot"] || SKIPPED.contains(&name) {
            continue;
        }
        let input = case["input"].clone();
        for (base, mode, rule, own) in [
            ("build ask", PermissionMode::Default, None, None),
            (
                "project ask rule",
                PermissionMode::Default,
                Some(RuleBehavior::Ask),
                None,
            ),
            (
                "always ask",
                PermissionMode::Default,
                None,
                Some(always.clone()),
            ),
            (
                "project deny rule",
                PermissionMode::Default,
                Some(RuleBehavior::Deny),
                None,
            ),
            ("plan deny", PermissionMode::Plan, None, None),
        ] {
            let table = Arc::new(MemoryFileRootTable::new());
            table.set(&SessionId::new("s1"), std::path::PathBuf::from(root));
            let gate = PolicyGate::new(match rule {
                Some(behavior) => rules(&[(behavior, tool)]),
                None => PermissionRules::default(),
            })
            .with_node_plan_mode(true)
            .with_memory_roots(table);
            let mut ctx = context(mode);
            ctx.base_mode = mode;
            ctx.workspace.root = EnvPath::new(case["workspaceRoot"].as_str().expect("workspace"));
            let decision = gate
                .decide(
                    &Named(tool, own.unwrap_or(PermissionDecision::Passthrough)),
                    &input,
                    &ctx,
                )
                .await;
            let overridden = case["overridden"][base].as_bool().expect("overridden");
            assert_eq!(
                matches!(decision, PermissionDecision::Allow { .. }),
                overridden,
                "{name}: {base}: {decision:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 300, "{checked}");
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

/// Node asks about a project ask rule before its plan gate (`service.ts` checks the rule first), and the memory rule keeps that
/// ask. This holds for every path, not only memory files.
#[tokio::test]
async fn an_ask_rule_asks_in_plan_mode_for_a_memory_file_and_any_other_path() {
    let path = format!("{ROOT}/fact.md");
    for rule in ["Write", "Edit(//home/u/**)", "Edit(//w/**)"] {
        let (gate, _) = gate_with(rules(&[(RuleBehavior::Ask, rule)]));
        for target in [path.as_str(), "/w/notes.md"] {
            let decision = write_decision(&gate, PermissionMode::Plan, target).await;
            let covered = rule == "Write"
                || (rule.contains("/home/u") && target == path)
                || (rule.contains("//w/") && target == "/w/notes.md");
            assert_eq!(asked(&decision), covered, "{rule} {target}: {decision:?}");
        }
    }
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

/// A PreToolUse hook's ask over a memory file the rule allows: Node merges the hook into the static decision first, so the
/// ask survives only where that decision is an allow.
#[tokio::test]
async fn a_hook_ask_over_a_safe_memory_file_applies_only_over_a_static_allow() {
    let (gate, _) = gate_with(PermissionRules::default());
    let tool = Named("Write", PermissionDecision::Passthrough);
    let safe = write(&format!("{ROOT}/fact.md"));
    for (mode, applies) in [
        (PermissionMode::Default, false),
        (PermissionMode::AcceptEdits, false),
        (PermissionMode::Plan, false),
        (PermissionMode::BypassPermissions, true),
    ] {
        assert_eq!(
            gate.hook_ask_applies(&tool, &safe, &context(mode)).await,
            applies,
            "{mode:?}"
        );
    }
    // Any other call keeps the hook's ask.
    for input in [
        write(&format!("{ROOT}/skills/fact.md")),
        write("/w/notes.md"),
    ] {
        assert!(
            gate.hook_ask_applies(&tool, &input, &context(PermissionMode::Default))
                .await
        );
    }
}

/// Node's recheck is the whole static decision: plan mode denies what it would ask, dont-ask turns an ask into a denial, and
/// yolo allows before any rule is read. The texts are the ones of the decision itself.
#[tokio::test]
async fn the_recheck_runs_the_whole_static_decision_with_node_s_texts() {
    let tool = Named("Write", PermissionDecision::Passthrough);
    let input = write("/w/notes.md");
    let gate = PolicyGate::default().with_node_plan_mode(true);
    assert_eq!(
        gate.recheck_updated_input(&tool, &input, &context(PermissionMode::Plan))
            .await,
        Some(deny(texts::PLAN_MODE_READ_ONLY))
    );
    assert_eq!(
        gate.recheck_updated_input(&tool, &input, &context(PermissionMode::DontAsk))
            .await,
        Some(deny(texts::dont_ask_rejected("Write")))
    );
    // Yolo allows before a project deny rule.
    let denied = PolicyGate::new(rules(&[(RuleBehavior::Deny, "Write")])).with_node_plan_mode(true);
    assert_eq!(
        denied
            .recheck_updated_input(&tool, &input, &context(PermissionMode::BypassPermissions))
            .await,
        None
    );
    assert_eq!(
        denied
            .recheck_updated_input(&tool, &input, &context(PermissionMode::Default))
            .await,
        Some(deny("Permission to use Write has been denied."))
    );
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
