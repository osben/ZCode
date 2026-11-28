//! The deferred-tool announcement in the local mode (specs/fork-rust-tool-search-mode.md): the same facts, Node's
//! `renderToolSearchAnnouncement` text. Every expected string is a golden generated from Node's real function
//! (`prompts/tests/golden/tool_search_local.json`).

use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::listing::ListingEntry;
use rust_cli_kernel_api::message::{AttachmentMessage, Message};
use serde_json::Value;

use super::*;

fn golden(key: &str) -> String {
    let all: Value = serde_json::from_str(include_str!(
        "../../prompts/tests/golden/tool_search_local.json"
    ))
    .unwrap();
    all["announcements"][key].as_str().unwrap().to_owned()
}

fn tools(names: &[&str]) -> Vec<ListingEntry> {
    names
        .iter()
        .map(|name| ListingEntry {
            name: (*name).to_owned(),
            line: (*name).to_owned(),
        })
        .collect()
}

fn recorded((_, data): (String, Value)) -> Message {
    Message::Attachment(AttachmentMessage {
        id: MessageId::new("a"),
        source: DEFERRED_TOOLS.to_owned(),
        text: String::new(),
        data,
    })
}

/// One step in the mode (`local` or off); the announcement joins the history like a committed attachment.
fn step(
    history: &mut Vec<Message>,
    now: &[&str],
    pending: Option<&[String]>,
    local: bool,
) -> Option<String> {
    let found = deferred_tools_for(history, &tools(now), pending, local)?;
    history.push(recorded(found.clone()));
    Some(found.0)
}

const MODES: [(&str, bool); 2] = [("off", false), ("local", true)];

#[test]
fn the_first_listing_matches_node() {
    for (mode, local) in MODES {
        let mut history = Vec::new();
        let text = step(
            &mut history,
            &["TaskStop", "mcp__srv__a", "mcp__srv__b"],
            None,
            local,
        );
        assert_eq!(text.unwrap(), golden(&format!("{mode}.added")), "{mode}");
    }
}

#[test]
fn a_return_after_a_removal_matches_node() {
    for (mode, local) in MODES {
        let mut history = Vec::new();
        step(&mut history, &["TaskStop", "mcp__srv__a"], None, local).unwrap();
        step(&mut history, &[], None, local).unwrap();
        let text = step(&mut history, &["TaskStop", "mcp__srv__a"], None, local).unwrap();
        assert_eq!(text, golden(&format!("{mode}.readded")), "{mode}");
    }
}

#[test]
fn a_removal_matches_node() {
    for (mode, local) in MODES {
        let mut history = Vec::new();
        step(&mut history, &["TaskStop", "mcp__srv__a"], None, local).unwrap();
        let text = step(&mut history, &[], None, local).unwrap();
        assert_eq!(text, golden(&format!("{mode}.removed")), "{mode}");
    }
}

#[test]
fn an_addition_with_a_removal_matches_node() {
    for (mode, local) in MODES {
        let mut history = Vec::new();
        step(&mut history, &["TaskStop"], None, local).unwrap();
        let text = step(&mut history, &["Zed"], None, local).unwrap();
        assert_eq!(text, golden(&format!("{mode}.mixed")), "{mode}");
    }
}

#[test]
fn connecting_servers_match_node() {
    for (mode, local) in MODES {
        let mut history = Vec::new();
        let pending = ["a".to_owned(), "b".to_owned()];
        let text = step(&mut history, &[], Some(&pending), local).unwrap();
        assert_eq!(text, golden(&format!("{mode}.pending")), "{mode}");
    }
}
