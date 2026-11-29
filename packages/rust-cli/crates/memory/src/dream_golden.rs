//! Test support: the goldens `scripts/rust-cli/project-memory-dream-goldens.ts` wrote from Node's real code.

use serde_json::Value;

pub(crate) fn text_golden() -> Value {
    serde_json::from_str(include_str!("../tests/golden/project-memory-dream.json"))
        .expect("the dream golden parses")
}

pub(crate) fn lock_golden() -> Value {
    serde_json::from_str(include_str!(
        "../tests/golden/project-memory-dream-lock.json"
    ))
    .expect("the dream lock golden parses")
}

pub(crate) fn journal_golden() -> Value {
    serde_json::from_str(include_str!(
        "../tests/golden/project-memory-dream-journal.json"
    ))
    .expect("the dream journal golden parses")
}

/// Strings of a JSON array.
pub(crate) fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
