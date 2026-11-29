#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "test: a temporary memory directory prepared with the standard library"
)]
//! The journal against Node's real code: the same scripts leave the same run files (as parsed values, the way Node reads them),
//! Node's files parse here and ours serialize to the same value, and the parse corpus is accepted and refused alike.

use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::dream_golden::{Counter, journal_golden};

/// Date.UTC(2026, 10, 29, 12, 0, 0), the clock of the generator.
const START_MS: i64 = 1_795_953_600_000;

fn ids() -> std::sync::Arc<dyn crate::ids::IdSource> {
    std::sync::Arc::new(Counter)
}

fn at(offset: i64) -> i64 {
    START_MS + offset
}

fn scenario(name: &str) -> Value {
    journal_golden()["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no scenario {name}"))
        .clone()
}

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The run files of the directory as parsed JSON with the ids replaced by symbols, in a stable order (the names carry random ids).
fn dump(root: &Path) -> Vec<Value> {
    let directory = root.join(DIRECTORY_NAME);
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut runs: Vec<Value> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
        .map(|entry| {
            let text = std::fs::read_to_string(entry.path()).unwrap();
            let mut run: Value = serde_json::from_str(&text).unwrap();
            run["id"] = json!("$RUN");
            for item in run["items"].as_array_mut().unwrap() {
                item["id"] = json!("$ITEM");
            }
            run
        })
        .collect();
    runs.sort_by_key(Value::to_string);
    runs
}

fn golden_runs(case: &Value) -> Vec<Value> {
    let mut runs: Vec<Value> = case["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["run"].clone())
        .collect();
    runs.sort_by_key(Value::to_string);
    runs
}

#[tokio::test]
async fn a_learned_run_leaves_the_files_node_leaves() {
    let case = scenario("learned run");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (file, body) in [
        ("a.md", "old a"),
        ("gone.md", "gone body"),
        ("same.md", "same body"),
        ("nested/n.md", "old n"),
    ] {
        write(root, file, body);
    }
    let handle = begin(root, Trigger::Manual, at(0), ids()).await.unwrap();
    for file in [
        "a.md",
        "b.md",
        "gone.md",
        "same.md",
        "temp.md",
        "nested/n.md",
    ] {
        handle
            .snapshot_before_first_touch(&root.join(file))
            .await
            .unwrap();
    }
    // The second snapshot of a file is a no-op: the first call counts.
    write(root, "a.md", "changed a");
    handle
        .snapshot_before_first_touch(&root.join("a.md"))
        .await
        .unwrap();
    write(root, "b.md", "new b");
    std::fs::remove_file(root.join("gone.md")).unwrap();
    write(root, "same.md", "other");
    write(root, "same.md", "same body");
    write(root, "temp.md", "x");
    std::fs::remove_file(root.join("temp.md")).unwrap();
    write(root, "nested/n.md", "new n");
    let mut refused = Vec::new();
    for bad in [
        root.join(DIRECTORY_NAME).join("x.md"),
        root.join(".FORK_DREAM-JOURNAL").join("x.md"),
        Path::new("/elsewhere/x.md").to_path_buf(),
        root.to_path_buf(),
    ] {
        let error = handle.snapshot_before_first_touch(&bad).await.unwrap_err();
        refused.push(error.to_string());
    }
    assert_eq!(
        refused,
        case["refused"]
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    );
    handle
        .finalize(Status::Succeeded, None, at(1000))
        .await
        .unwrap();
    // A second finalize replaces the outcome (the commit failure path) and reads `after` again.
    handle
        .finalize(Status::Failed, Some("commit_failed"), at(2000))
        .await
        .unwrap();
    assert_eq!(dump(root), golden_runs(&case));
}

#[tokio::test]
async fn a_run_that_changed_nothing_and_a_failed_one() {
    let case = scenario("nothing and failed");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "a.md", "a");
    let nothing = begin(root, Trigger::Manual, at(0), ids()).await.unwrap();
    nothing
        .snapshot_before_first_touch(&root.join("a.md"))
        .await
        .unwrap();
    nothing
        .finalize(Status::Succeeded, None, at(1))
        .await
        .unwrap();
    let failed = begin(root, Trigger::Scheduled, at(10), ids())
        .await
        .unwrap();
    failed
        .snapshot_before_first_touch(&root.join("a.md"))
        .await
        .unwrap();
    write(root, "a.md", "b");
    failed
        .finalize(Status::Failed, Some("aborted"), at(11))
        .await
        .unwrap();
    assert_eq!(dump(root), golden_runs(&case));
}

#[tokio::test]
async fn skip_rows_are_capped_on_their_own() {
    let case = scenario("skip rows");
    let dir = tempfile::tempdir().unwrap();
    for index in 0..12 {
        let reason = if index % 2 == 0 {
            "lock_held"
        } else {
            "no_new_turns"
        };
        record_skip(
            dir.path(),
            Trigger::Manual,
            reason,
            at(index * 1000),
            &Counter,
        )
        .await
        .unwrap();
    }
    let listed = list_runs(dir.path(), RUN_LIMIT).await.unwrap();
    assert_eq!(listed.len() as u64, case["count"].as_u64().unwrap());
    assert_eq!(
        dump(dir.path()).len() as u64,
        case["files"].as_u64().unwrap()
    );
    assert_eq!(
        listed[0].reason_code.as_deref(),
        case["newestReason"].as_str()
    );
    assert_eq!(
        listed.last().unwrap().started_at,
        case["oldestStartedAt"].as_str().unwrap()
    );
}

#[tokio::test]
async fn the_total_cap_evicts_skip_rows_first() {
    let case = scenario("total cap");
    let dir = tempfile::tempdir().unwrap();
    for index in 0..32 {
        let handle = begin(dir.path(), Trigger::Manual, at(index * 1000), ids())
            .await
            .unwrap();
        handle
            .finalize(Status::Succeeded, None, at(index * 1000 + 1))
            .await
            .unwrap();
        if index % 8 == 0 {
            record_skip(
                dir.path(),
                Trigger::Manual,
                "lock_held",
                at(index * 1000 + 500),
                &Counter,
            )
            .await
            .unwrap();
        }
    }
    let listed = list_runs(dir.path(), 100).await.unwrap();
    assert_eq!(listed.len() as u64, case["count"].as_u64().unwrap());
    assert_eq!(
        listed
            .iter()
            .filter(|run| run.outcome == Outcome::Skipped)
            .count() as u64,
        case["skipped"].as_u64().unwrap()
    );
    assert_eq!(
        listed.last().unwrap().started_at,
        case["oldest"].as_str().unwrap()
    );
    assert_eq!(listed[0].started_at, case["newest"].as_str().unwrap());
}

#[tokio::test]
async fn an_interrupted_run_is_settled_from_disk_by_the_next_begin() {
    let case = scenario("interrupted run");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "a.md", "after crash");
    let mut stored = case["stored"].clone();
    // Node's generator wrote its own start time (5 seconds before the clock); only the shape matters here.
    stored["startedAt"] = json!(rust_iso(at(-5000)));
    write(
        root,
        &format!("{DIRECTORY_NAME}/stale-run.json"),
        &stored.to_string(),
    );
    begin(root, Trigger::Manual, at(0), ids()).await.unwrap();
    assert_eq!(dump(root), golden_runs(&case));
}

fn rust_iso(ms: i64) -> String {
    crate::extraction_prompt::iso_timestamp(ms)
}

#[tokio::test]
async fn nodes_run_files_parse_here_and_serialize_to_the_same_value() {
    for name in ["learned run", "nothing and failed", "interrupted run"] {
        for run in golden_runs(&scenario(name)) {
            let parsed = parse_run(&run.to_string(), "$RUN").unwrap_or_else(|| panic!("{name}"));
            assert_eq!(run_to_value(&parsed), run, "{name}");
        }
    }
}

#[tokio::test]
async fn the_parse_corpus_is_accepted_and_refused_as_node_does() {
    let case = scenario("parse corpus");
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join(DIRECTORY_NAME);
    std::fs::create_dir_all(&directory).unwrap();
    for entry in case["corpus"].as_array().unwrap() {
        write(
            dir.path(),
            &format!("{DIRECTORY_NAME}/{}.json", entry["id"].as_str().unwrap()),
            entry["text"].as_str().unwrap(),
        );
        let accepted = parse_run(
            entry["text"].as_str().unwrap(),
            entry["id"].as_str().unwrap(),
        )
        .is_some();
        assert_eq!(
            accepted,
            entry["accepted"].as_bool().unwrap(),
            "{}",
            entry["name"]
        );
    }
    let listed = list_runs(dir.path(), 100).await.unwrap();
    let mut ids: Vec<String> = listed.iter().map(|run| run.id.clone()).collect();
    ids.sort();
    let mut expected: Vec<String> = case["corpus"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["accepted"] == true)
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect();
    expected.sort();
    assert_eq!(ids, expected);
    let mut renamed: Vec<String> = std::fs::read_dir(&directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".corrupt-"))
        .map(|name| match name.rsplit_once(".corrupt-") {
            Some((head, _)) => format!("{head}.corrupt-$SUFFIX"),
            None => name,
        })
        .collect();
    renamed.sort();
    assert_eq!(
        renamed,
        case["renamed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    );
}

/// Review round 1: an offset that holds a multi-byte character is a corrupt timestamp. Node refuses it and renames the file aside;
/// a slice through the character would panic after the lock lease was taken.
#[tokio::test]
async fn a_timestamp_with_a_multibyte_offset_is_refused_not_a_panic() {
    assert_eq!(parse_date_ms("2026-11-29T12:00\u{e9}xxxx"), None);
    assert_eq!(parse_date_ms("2026-11-29T12:00:00+\u{e9}:00"), None);
    let case = scenario("interrupted run");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "a.md", "after crash");
    let mut stored = case["stored"].clone();
    stored["startedAt"] = json!("2026-11-29T12:00\u{e9}xxxx");
    write(
        root,
        &format!("{DIRECTORY_NAME}/stale-run.json"),
        &stored.to_string(),
    );
    begin(root, Trigger::Manual, at(0), ids()).await.unwrap();
    let renamed: Vec<String> = std::fs::read_dir(root.join(DIRECTORY_NAME))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("stale-run.json.corrupt-"))
        .collect();
    assert_eq!(renamed.len(), 1);
}
