//! The pieces of Node's nested AGENTS.md discovery that the golden does not reach directly: the tag escape, the marker, the
//! history probe over `Message`s, the path rules, the miss cache and the reader.

use rust_cli_kernel_api::ids::{MessageId, ToolUseId};
use rust_cli_kernel_api::message::{
    AssistantMessage, ContentBlock, ToolResultContent, UserMessage, UserOrigin,
};
use serde_json::json;

use super::*;
use crate::nested_node_history::{marker, probe};

fn assistant(calls: &[(&str, &str, Value)]) -> Message {
    Message::Assistant(AssistantMessage {
        id: MessageId::new("a"),
        content: calls
            .iter()
            .map(|(id, name, input)| ContentBlock::ToolUse {
                id: ToolUseId::new(*id),
                name: (*name).to_owned(),
                input: input.clone(),
            })
            .collect(),
        model: "m".to_owned(),
        stop_reason: None,
        usage: None,
    })
}

fn results(answers: &[(&str, &str, bool)]) -> Message {
    Message::User(UserMessage {
        stall_execution: None,
        workflow_meta: None,
        epilogue_start: None,
        intent: None,
        id: MessageId::new("u"),
        content: answers
            .iter()
            .map(|(id, text, is_error)| ContentBlock::ToolResult {
                tool_use_id: ToolUseId::new(*id),
                content: vec![ToolResultContent::Text {
                    text: (*text).to_owned(),
                }],
                is_error: *is_error,
            })
            .collect(),
        origin: UserOrigin::ToolResult {
            assistant: MessageId::new("a"),
        },
    })
}

fn linux() -> Paths {
    Paths::new("linux")
}

#[test]
fn the_escape_neutralizes_the_tags_node_rejects() {
    assert_eq!(
        escape_tags("a <system-reminder> b"),
        "a &lt;system-reminder> b"
    );
    assert_eq!(escape_tags("</SYSTEM-REMINDER >"), "&lt;/SYSTEM-REMINDER >");
    assert_eq!(escape_tags("<system-reminder"), "&lt;system-reminder");
    // `\b`: another word character after the name is not the tag.
    assert_eq!(escape_tags("<system-reminders>"), "<system-reminders>");
    assert_eq!(escape_tags("<system-reminder_x"), "<system-reminder_x");
    assert_eq!(escape_tags("<system-reminder-x"), "&lt;system-reminder-x");
    assert_eq!(escape_tags("< system-reminder"), "< system-reminder");
    assert_eq!(escape_tags("<<system-reminder>"), "<&lt;system-reminder>");
    assert_eq!(escape_tags("no tags <b> here"), "no tags <b> here");
}

#[test]
fn the_wrapper_is_node_s() {
    assert_eq!(
        wrap(&["a".to_owned(), "b".to_owned()]),
        "<system-reminder>\na\nb\n</system-reminder>"
    );
}

#[test]
fn a_marker_round_trips_a_path_with_quotes_and_backslashes() {
    let tricky = "/w/we\"ird\\dir/AGENTS.md";
    let line = marker(tricky, 7);
    assert_eq!(
        line,
        "[nested-agents-md path=\"/w/we\\\"ird\\\\dir/AGENTS.md\" bytes=7]"
    );
    let window = vec![
        assistant(&[("c", "Bash", json!({}))]),
        results(&[(
            "c",
            &format!("out\n\n<system-reminder>\n{line}\nintro\nbody\n</system-reminder>"),
            false,
        )]),
    ];
    let seen = probe(&window, linux(), "/w");
    assert!(seen.delivered.contains(tricky));
    assert_eq!(seen.bytes, 7);
}

#[test]
fn the_probe_reads_only_the_marker_lines_at_the_head_of_a_block() {
    let fake = format!(
        "<system-reminder>\nnot a marker\n{}\n</system-reminder>",
        marker("/w/a/AGENTS.md", 5)
    );
    let two = format!(
        "x\n\n<system-reminder>\n{}\n{}\nintro\n{}\n</system-reminder>",
        marker("/w/b/AGENTS.md", 3),
        marker("/w/c/AGENTS.md", 4),
        marker("/w/d/AGENTS.md", 9)
    );
    let window = vec![
        assistant(&[("1", "Bash", json!({})), ("2", "Bash", json!({}))]),
        results(&[("1", &fake, false), ("2", &two, false)]),
    ];
    let seen = probe(&window, linux(), "/w");
    let mut keys: Vec<&String> = seen.delivered.iter().collect();
    keys.sort();
    assert_eq!(keys, ["/w/b/AGENTS.md", "/w/c/AGENTS.md"]);
    assert_eq!(seen.bytes, 7);
}

#[test]
fn a_marker_with_a_bad_byte_count_or_a_stray_tail_is_not_a_marker() {
    for line in [
        "[nested-agents-md path=\"/w/a\" bytes=]",
        "[nested-agents-md path=\"/w/a\" bytes=1x]",
        "[nested-agents-md path=\"/w/a\" bytes=1] ",
        "[nested-agents-md path=/w/a bytes=1]",
        "[nested-agents-md path=\"/w/a bytes=1]",
    ] {
        let text = format!("<system-reminder>\n{line}\n</system-reminder>");
        let window = vec![
            assistant(&[("c", "Bash", json!({}))]),
            results(&[("c", &text, false)]),
        ];
        assert!(probe(&window, linux(), "/w").delivered.is_empty(), "{line}");
    }
}

#[test]
fn a_full_read_counts_when_its_body_is_numbered_and_not_the_unchanged_stub() {
    let read = |id: &str, input: Value, text: &str, is_error: bool| {
        vec![
            assistant(&[(id, "Read", input)]),
            results(&[(id, text, is_error)]),
        ]
    };
    let counts = |window: Vec<Message>| {
        probe(&window, linux(), "/w/pkg")
            .delivered
            .contains("/w/pkg/AGENTS.md")
    };
    assert!(counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md"}),
        "1\tbody",
        false
    )));
    // A relative path resolves against the live cwd.
    assert!(counts(read(
        "r",
        json!({"file_path": "AGENTS.md"}),
        "1\tbody",
        false
    )));
    // A later numbered line is enough.
    assert!(counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md"}),
        "warn\n1\tbody",
        false
    )));
    assert!(!counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md", "offset": 1}),
        "1\tbody",
        false
    )));
    assert!(!counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md", "limit": 3}),
        "1\tbody",
        false
    )));
    assert!(!counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md"}),
        "1\tbody",
        true
    )));
    assert!(!counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md"}),
        "10\tbody",
        false
    )));
    assert!(!counts(read(
        "r",
        json!({"file_path": "/w/pkg/AGENTS.md"}),
        "Wasted call \u{2014} file unchanged since your last Read. Refer to that earlier tool_result instead.",
        false
    )));
    // A Write is not a Read.
    let write = vec![
        assistant(&[("w", "Write", json!({"file_path": "/w/pkg/AGENTS.md"}))]),
        results(&[("w", "1\tbody", false)]),
    ];
    assert!(!counts(write));
}

#[test]
fn only_the_window_after_the_boundary_is_read() {
    // The probe takes the window it is given; the caller cuts it at the compaction boundary.
    let window: Vec<Message> = Vec::new();
    let seen = probe(&window, linux(), "/w");
    assert!(seen.delivered.is_empty());
    assert_eq!(seen.bytes, 0);
}

#[test]
fn the_keys_fold_letter_case_on_darwin_and_windows_only() {
    assert_eq!(Paths::new("linux").key("/W/Pkg"), "/W/Pkg");
    assert_eq!(Paths::new("darwin").key("/W/Pkg"), "/w/pkg");
    assert_eq!(Paths::new("win32").key("c:\\W\\Pkg"), "c:\\w\\pkg");
    // A Git Bash path and an extended prefix are the same Windows path.
    assert_eq!(Paths::new("win32").key("/c/W/Pkg"), "c:\\w\\pkg");
    assert_eq!(Paths::new("win32").key("\\\\?\\C:\\W\\Pkg"), "c:\\w\\pkg");
}

#[test]
fn a_path_resolves_against_the_cwd_without_trim_or_home() {
    let paths = linux();
    assert_eq!(paths.resolve("src/a.ts", "/w/pkg"), "/w/pkg/src/a.ts");
    assert_eq!(paths.resolve("../x.ts", "/w/pkg"), "/w/x.ts");
    assert_eq!(paths.resolve("/abs/x.ts", "/w/pkg"), "/abs/x.ts");
    // No `~` expansion and no trim.
    assert_eq!(paths.resolve("~/x.ts", "/w"), "/w/~/x.ts");
    assert_eq!(paths.resolve(" x.ts", "/w"), "/w/ x.ts");
    assert_eq!(
        Paths::new("win32").resolve("/c/ws/a.ts", "C:\\r"),
        "C:\\ws\\a.ts"
    );
    assert_eq!(
        Paths::new("win32").resolve("src\\a.ts", "c:\\r\\ws"),
        "C:\\r\\ws\\src\\a.ts"
    );
}

#[test]
fn containment_is_strict_and_uses_the_folded_keys() {
    let linux = linux();
    assert!(linux.strictly_inside("/w/pkg", "/w"));
    assert!(!linux.strictly_inside("/w", "/w"));
    assert!(!linux.strictly_inside("/w2/pkg", "/w"));
    assert!(!linux.strictly_inside("/", "/w"));
    assert!(!linux.strictly_inside("/W/pkg", "/w"));
    assert!(Paths::new("darwin").strictly_inside("/W/pkg", "/w"));
    assert!(Paths::new("win32").strictly_inside("C:\\W\\pkg", "c:\\w"));
    assert!(!Paths::new("win32").strictly_inside("D:\\w\\pkg", "c:\\w"));
}

#[test]
fn relative_paths_are_shown_with_forward_slashes_in_the_spelling_of_the_file() {
    assert_eq!(linux().display("/w", "/w/pkg/AGENTS.md"), "pkg/AGENTS.md");
    assert_eq!(
        Paths::new("win32").display("C:\\r\\ws", "C:\\r\\WS\\Pkg\\AGENTS.md"),
        "Pkg/AGENTS.md"
    );
    // Node's posix `path.relative` is case-sensitive: a differently spelled path goes up and back down.
    assert_eq!(
        Paths::new("darwin").display("/w", "/W/pkg/AGENTS.md"),
        "../W/pkg/AGENTS.md"
    );
}

#[test]
fn depth_counts_the_folders_below_the_root() {
    let paths = linux();
    assert_eq!(paths.depth("/w/a", "/w"), 1);
    assert_eq!(paths.depth("/w/a/b/c", "/w"), 3);
}

#[test]
fn a_miss_is_known_for_thirty_seconds_and_forgotten_with_its_session() {
    let misses = Misses::default();
    let session = SessionId::new("s");
    assert!(!misses.known(&session, "/w/a/agents.md", 0));
    misses.record(&session, "/w/a/agents.md".to_owned(), 1_000);
    assert!(misses.known(&session, "/w/a/agents.md", 30_999));
    assert!(!misses.known(&session, "/w/a/agents.md", 31_000));
    misses.record(&session, "/w/b".to_owned(), 0);
    assert!(!misses.known(&SessionId::new("other"), "/w/b", 1));
    misses.forget(&session);
    assert!(!misses.known(&session, "/w/b", 1));
}

#[test]
fn the_targets_of_each_tool() {
    let paths = linux();
    let of = |tool: &str, input: Value| {
        let found = targets(paths, tool, &input, "/w/pkg");
        (
            found
                .locations
                .iter()
                .map(|(path, kind)| {
                    let kind = match kind {
                        Kind::File => "file",
                        Kind::Directory => "dir",
                        Kind::Unknown => "unknown",
                    };
                    format!("{kind} {path}")
                })
                .collect::<Vec<_>>(),
            found.touched,
        )
    };
    assert_eq!(
        of("Read", json!({"file_path": "src/a.ts"})),
        (
            vec!["file /w/pkg/src/a.ts".to_owned()],
            vec!["/w/pkg/src/a.ts".to_owned()]
        )
    );
    assert_eq!(
        of("Edit", json!({"file_path": "/w/x.ts"})).0,
        ["file /w/x.ts"]
    );
    assert_eq!(
        of("Write", json!({"file_path": "  "})).0,
        Vec::<String>::new()
    );
    assert_eq!(
        of("Glob", json!({"path": "src", "pattern": "*"})).0,
        ["unknown /w/pkg/src"]
    );
    assert_eq!(of("Grep", json!({"pattern": "x"})).0, ["dir /w/pkg"]);
    assert_eq!(
        of("Grep", json!({"path": "\t", "pattern": "x"})).0,
        ["dir /w/pkg"]
    );
    assert_eq!(of("Bash", json!({"command": "ls"})).0, ["dir /w/pkg"]);
    assert_eq!(of("WebFetch", json!({"url": "x"})).0, Vec::<String>::new());
    // Node does not trim a path that is not blank.
    assert_eq!(
        of("Read", json!({"file_path": " a.ts"})).0,
        ["file /w/pkg/ a.ts"]
    );
}

#[test]
fn a_file_that_grew_after_the_stat_is_cut_by_the_bytes_that_were_read() {
    use crate::nested_node_read::read;
    // The stat said 10 bytes; 20 000 were read.
    let bytes = vec![b'a'; 20_000];
    let got = read(&bytes, 10).expect("text");
    assert!(got.truncated);
    assert_eq!(got.bytes_read, 16_384);
    assert_eq!(got.size, 20_000);
    // A file of exactly the limit is whole.
    let whole = read(&bytes[..16_384], 16_384).expect("text");
    assert!(!whole.truncated);
}
