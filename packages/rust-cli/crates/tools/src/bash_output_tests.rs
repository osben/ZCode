//! Bash 结果文本（期望值逐字固定）。

use rust_cli_kernel_api::ids::{OperationId, ShellTaskId};

use super::*;

/// The session finds the launched command in these texts (`launched_task`), so the wording and the reader move together.
#[test]
fn the_launch_texts_name_the_task_the_session_reads() {
    use rust_cli_kernel_api::env::BackgroundReason;
    use rust_cli_kernel_api::env_shell::launched_task;
    let task = ShellTaskId::new("b1a2b3c4d");
    assert_eq!(
        launched_task(&backgrounded(&task, "/o/b1a2b3c4d.output")),
        Some(task.clone())
    );
    for reason in [BackgroundReason::User, BackgroundReason::DeliverMessage] {
        assert_eq!(
            launched_task(&backgrounded_by(reason, &task, "/o/x.output")),
            Some(task.clone())
        );
    }
    assert_eq!(
        launched_task(&moved_to_background(
            5_000,
            &task,
            "/o/x.output",
            Some(60_000)
        )),
        Some(task)
    );
    assert_eq!(launched_task("Command exited with code 0"), None);
    // Desktop task ids are sanitized tool call ids and may contain periods.
    let dotted = desktop_task_id("call.123.a");
    assert_eq!(
        launched_task(&backgrounded(&dotted, "/o/call.123.a-stdout.log")),
        Some(dotted.clone())
    );
    assert_eq!(
        launched_task(&backgrounded_by(
            BackgroundReason::User,
            &dotted,
            "/o/x.log"
        )),
        Some(dotted)
    );
}

#[test]
fn task_ids_are_stable_and_well_shaped() {
    let id = task_id(&OperationId::new("op_1"));
    assert_eq!(id, task_id(&OperationId::new("op_1")));
    assert_ne!(id, task_id(&OperationId::new("op_2")));
    assert_eq!(id.as_str().len(), 9);
    assert!(id.as_str().starts_with('b'));
    assert!(
        id.as_str()[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
    );
}

/// Fork (node_desktop): the desktop task id is Node's sanitized tool-call id
/// (`sanitizePathSegment`), so the environment can derive the adapter layout
/// `<root>/<session>/<toolCallId>-stdout.log` from the task id alone.
#[test]
fn desktop_task_ids_use_nodes_path_segment_sanitizer() {
    assert_eq!(
        desktop_task_id("toolu_bdo_small").as_str(),
        "toolu_bdo_small"
    );
    // Safe characters stay, everything else becomes `_`, the cap is 120 characters.
    assert_eq!(desktop_task_id("a/b c:d").as_str(), "a_b_c_d");
    assert_eq!(desktop_task_id("中文").as_str(), "__");
    assert_eq!(
        desktop_task_id(&"x".repeat(130)).as_str().len(),
        120,
        "capped at 120 characters"
    );
    assert_eq!(desktop_task_id("").as_str(), "unknown");
    assert_eq!(desktop_task_id("///").as_str(), "___");
}

/// Fork (node_desktop): Node's read-failure text from `BashFileOutput.result`.
#[test]
fn the_unavailable_text_matches_node() {
    assert_eq!(
        unavailable("/tmp/zcode-bash-1/s1/toolu_x-stdout.log", "ENOENT"),
        "<bash output unavailable: output file /tmp/zcode-bash-1/s1/toolu_x-stdout.log could not be read (ENOENT).>"
    );
}

#[test]
fn durations_and_exit_code_semantics() {
    assert!(!is_error("grep", 1));
    assert!(is_error("grep", 2));
    assert!(!is_error("diff", 1));
    assert!(is_error("npm", 1));
    assert!(!is_error("npm", 0));
}

/// 超时文字里的时长不带选项地格式化（与 kernel-api `metering::format_duration` 同一个，
/// 修复线 F58）：整分钟也写秒，`2m 0s`；有天时写到分钟。以前这里另有一份只写非零单位的格式（`2m`、`1h 5s`）。
#[test]
fn timeouts_spell_the_duration_in_full() {
    assert_eq!(timed_out(120_000, ""), "Command timed out after 2m 0s");
    assert_eq!(timed_out(3_605_000, ""), "Command timed out after 1h 0m 5s");
    assert_eq!(timed_out(90_500, ""), "Command timed out after 1m 31s");
    assert_eq!(
        timed_out(86_400_000, ""),
        "Command timed out after 1d 0h 0m"
    );
    assert_eq!(timed_out(59_999, ""), "Command timed out after 59s");
}

#[test]
fn failures_and_timeouts_put_the_exit_code_first() {
    assert_eq!(failure(3, "out\nerr\n"), "Exit code 3\nout\nerr\n");
    assert_eq!(failure(1, ""), "Exit code 1");
    assert_eq!(timed_out(1_000, ""), "Command timed out after 1s");
    assert_eq!(
        timed_out(1_000, "early\n"),
        "Command timed out after 1s\nearly\n"
    );
}

#[test]
fn success_strips_blank_lines_and_reports_cwd_resets() {
    assert_eq!(strip_output("\n\n  \nfirst\n\nlast  \n\n"), "first\n\nlast");
    assert_eq!(
        success("/\n", 2, "/tmp/b.output", Some("/w")),
        "/\nShell cwd was reset to /w"
    );
    assert_eq!(success("", 0, "/tmp/b.output", None), "");
}

#[test]
fn large_outputs_point_at_the_output_file() {
    let text: String = (1..=20_000).map(|n| format!("{n}\n")).collect();
    let head = &text[..INLINE_LIMIT];
    let shown = success(head, text.len() as u64, "/tmp/b1.output", None);
    assert!(shown.starts_with(
        "<persisted-output>\nOutput too large (106.3KB). Full output saved to: /tmp/b1.output\n\nPreview (first 2KB):\n1\n2\n"
    ));
    assert!(shown.ends_with("526\n527\n...\n</persisted-output>"));
}

#[test]
fn background_texts_are_verbatim() {
    let task = ShellTaskId::new("bxwig2fjb");
    assert_eq!(
        backgrounded(&task, "/t/bxwig2fjb.output"),
        "Command running in background with ID: bxwig2fjb. Output is being written to: /t/bxwig2fjb.output. You will be notified when it completes. To check interim output, use Read on that file path."
    );
}

/// 修复线 L-A（tui-input.md §11）：被要求转后台时的两种说法（对照实现的原文）。
#[test]
fn a_requested_move_explains_why() {
    use rust_cli_kernel_api::env::BackgroundReason;
    let task = ShellTaskId::new("b1");
    assert_eq!(
        backgrounded_by(BackgroundReason::User, &task, "/tmp/b1.output"),
        "Command was manually backgrounded by user with ID: b1. Output is being written to: /tmp/b1.output."
    );
    assert_eq!(
        backgrounded_by(BackgroundReason::DeliverMessage, &task, "/tmp/b1.output"),
        "Command was moved to the background (ID: b1) so that a message that arrived while it was running can reach you; it was not interrupted. Output is being written to: /tmp/b1.output. You will be notified when it completes. To check interim output, use Read on that file path."
    );
}

/// Node `formatProviderErrorContent` (bash-model-content.ts): a hard timeout is a provider error, so the
/// timeout line comes first, the output keeps its leading blank lines, and there is no abort marker.
#[test]
fn a_desktop_timeout_reads_the_timeout_line_without_an_abort_marker() {
    assert_eq!(desktop_timed_out(1_000, ""), "Command timed out after 1s");
    assert_eq!(
        desktop_timed_out(1_000, "\n\npartial\n"),
        "Command timed out after 1s\n\n\npartial"
    );
    assert_eq!(desktop_timed_out(50, ""), "Command timed out after 0s");
}
