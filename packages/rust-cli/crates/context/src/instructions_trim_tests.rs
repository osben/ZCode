//! The announced body of an instruction file is trimmed as JavaScript `trim()` does under the Node profile (U+0085 stays,
//! U+FEFF goes; specs/fork-rust-nested-agents-md.md N5) and as `str::trim` does everywhere else (the TUI is unchanged).

use rust_cli_kernel_api::message::Message;

use crate::instructions::{Layout, Reason, announce_with, current, current_with};
use crate::rules::Kind;
use crate::rules::RuleFile;

fn file(content: &str) -> RuleFile {
    RuleFile {
        path: "/w/AGENTS.md".to_owned(),
        kind: Kind::Project,
        content: content.to_owned(),
        globs: None,
        parent: None,
    }
}

const EDGES: &str = "\u{85}\u{feff}body\u{feff}\u{85}";

#[test]
fn the_tui_trims_with_str_trim_and_the_desktop_with_javascript_trim() {
    // `str::trim` strips U+0085 and keeps U+FEFF; JavaScript is the other way round.
    let tui = current(&[file("\u{85} body \u{feff}")]);
    assert_eq!(tui[0].content, "body \u{feff}");
    let node = current_with(&[file("\u{85} body \u{feff}")], true);
    assert_eq!(node[0].content, "\u{85} body");
    // JavaScript stops at the first character that is not white space, so U+0085 shields what is behind it.
    assert_eq!(current_with(&[file(EDGES)], true)[0].content, EDGES);
    assert_eq!(current(&[file(EDGES)])[0].content, "\u{feff}body\u{feff}");
}

#[test]
fn the_announcement_text_carries_the_trimmed_body_of_its_profile() {
    let history: Vec<Message> = Vec::new();
    let files = [file(EDGES)];
    let node = Layout {
        js_trim: true,
        ..Layout::default()
    };
    let (text, data) = announce_with(&history, &files, Reason::SessionStart, node).unwrap();
    assert!(text.contains(&format!("\n\n{EDGES}")), "{text:?}");
    assert_eq!(data["files"][0]["content"], EDGES);
    let (tui_text, _) =
        announce_with(&history, &files, Reason::SessionStart, Layout::default()).unwrap();
    assert!(!tui_text.contains('\u{85}'), "{tui_text:?}");
}
