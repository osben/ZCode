use super::*;

fn text(value: &str) -> ToolResultContent {
    ToolResultContent::Text {
        text: value.to_owned(),
    }
}

const BLOCK: &str = "<system-reminder>\n[nested-agents-md path=\"/w/a/AGENTS.md\" bytes=3]\nintro\nInstructions from: a/AGENTS.md\nabc\n</system-reminder>";

#[test]
fn the_reminder_goes_after_the_text_with_a_blank_line() {
    let mut content = vec![text("1\tfile text")];
    append(&mut content, BLOCK);
    assert_eq!(content, vec![text(&format!("1\tfile text\n\n{BLOCK}"))]);
}

#[test]
fn a_result_of_several_blocks_gets_a_block_of_its_own() {
    let mut content = vec![text("one"), text("two")];
    append(&mut content, BLOCK);
    assert_eq!(content, vec![text("one"), text("two"), text(BLOCK)]);
}

#[test]
fn strip_undoes_append_for_both_shapes() {
    for original in [vec![text("1\tfile text")], vec![text("one"), text("two")]] {
        let mut content = original.clone();
        append(&mut content, BLOCK);
        assert_eq!(strip_content(&content), original);
    }
    assert_eq!(strip(&format!("text\n\n{BLOCK}")), "text");
    assert_eq!(strip(&format!("\n\n{BLOCK}")), "");
}

#[test]
fn strip_leaves_other_reminders_and_plain_text_alone() {
    let hook = "text\n\n<system-reminder>\nhook says\n</system-reminder>";
    assert_eq!(strip(hook), hook);
    assert_eq!(strip("plain"), "plain");
    // A block that is not at the end is not ours.
    let inner = format!("{BLOCK}\n\nmore text");
    assert_eq!(strip(&inner), inner);
    let image = ToolResultContent::ToolReference {
        tool_name: "X".to_owned(),
    };
    assert_eq!(strip_content(std::slice::from_ref(&image)), vec![image]);
}

#[test]
fn the_result_text_is_the_non_empty_text_blocks_joined_by_a_blank_line() {
    assert_eq!(
        result_text(&[text("a"), text(""), text("b")]).as_deref(),
        Some("a\n\nb")
    );
    assert_eq!(result_text(&[]).as_deref(), Some(""));
    let reference = ToolResultContent::ToolReference {
        tool_name: "X".to_owned(),
    };
    assert_eq!(result_text(&[text("a"), reference]), None);
}

#[test]
fn the_budgets_are_the_node_handlers() {
    assert_eq!(result_budget_bytes("Read"), 262_144);
    assert_eq!(result_budget_bytes("Edit"), 100_000);
    assert_eq!(result_budget_bytes("Write"), 100_000);
    assert_eq!(result_budget_bytes("Glob"), 100_000);
    assert_eq!(result_budget_bytes("Grep"), 20_000);
    assert_eq!(result_budget_bytes("Bash"), 30_000);
    assert_eq!(result_budget_bytes("Anything"), 100_000);
}

#[test]
fn a_reservation_refuses_a_duplicate_and_counts_pending_bytes_once() {
    let none = HashSet::new();
    let mut held = NestedReservation::default();
    assert_eq!(held.reserve("a", 100, 150, &none), Reserved::Reserved);
    assert_eq!(held.reserve("a", 1, 150, &none), Reserved::Duplicate);
    assert_eq!(held.reserve("b", 51, 150, &none), Reserved::OverBudget);
    assert_eq!(held.reserve("b", 50, 150, &none), Reserved::Reserved);
    assert!(held.holds("a"));
    // Once the history shows "a", its bytes are the history's, not the reservation's.
    let shown: HashSet<String> = ["a".to_owned()].into();
    assert_eq!(held.pending_bytes(&shown), 50);
    assert_eq!(held.pending_bytes(&none), 150);
}

#[test]
fn strip_cuts_only_the_appended_part_of_an_output_that_has_a_reminder_of_its_own() {
    // The tool's own output begins with a reminder block and goes on; ours is appended after it.
    let own = "<system-reminder>\n[nested-agents-md path=\"/w/x/AGENTS.md\" bytes=1]\nown\n</system-reminder>\n\nmore output";
    let mut content = vec![text(own)];
    assert_eq!(strip_content(&content), content, "nothing was appended");
    append(&mut content, BLOCK);
    assert_eq!(strip_content(&content), vec![text(own)]);
}

#[test]
fn an_empty_result_gets_a_lone_reminder_block_and_loses_it_again() {
    let mut content: Vec<ToolResultContent> = Vec::new();
    append(&mut content, BLOCK);
    assert_eq!(content, vec![text(BLOCK)]);
    assert_eq!(strip_content(&content), Vec::<ToolResultContent>::new());
}
