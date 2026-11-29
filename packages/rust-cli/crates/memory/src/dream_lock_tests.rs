#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test: a temporary memory directory prepared with the standard library"
)]
//! The lock marker against Node's real code: every marker form of the golden decides the same, and the bytes of the marker after
//! acquire, success and restore equal Node's. Process ids are the symbols of the golden.

use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::dream_golden::{Counter, lock_golden};

fn symbols() -> HashMap<&'static str, String> {
    let dead = std::process::Command::new("sh")
        .args(["-c", ":"])
        .spawn()
        .and_then(|mut child| child.wait().map(|_| child.id()))
        .expect("a short process");
    HashMap::from([
        ("$SELF", std::process::id().to_string()),
        ("$PARENT", std::os::unix::process::parent_id().to_string()),
        ("$DEAD", dead.to_string()),
    ])
}

fn expand(template: &str, table: &HashMap<&str, String>) -> String {
    table.iter().fold(template.to_owned(), |text, (name, pid)| {
        text.replace(name, pid)
    })
}

/// The marker with this run's token and pids replaced by the golden's symbols.
fn normalize(raw: &str, table: &HashMap<&str, String>) -> String {
    let token_at = raw.find("\"token\":\"").map(|at| at + "\"token\":\"".len());
    let mut text = match token_at.and_then(|start| raw[start..].find('"').map(|end| (start, end))) {
        Some((start, end)) => format!("{}$TOKEN{}", &raw[..start], &raw[start + end..]),
        None => raw.to_owned(),
    };
    for (name, pid) in table {
        text = text.replace(&format!("\"pid\":{pid}"), &format!("\"pid\":{name}"));
    }
    text
}

fn set_mtime(path: &Path, ms: f64) {
    let when = UNIX_EPOCH + Duration::from_secs_f64(ms / 1000.0);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn mtime_ms(path: &Path) -> f64 {
    std::fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0
}

fn root_with(marker: &Value, now: f64, table: &HashMap<&str, String>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    if let Some(marker) = marker.as_object() {
        let path = dir.path().join(".consolidate-lock");
        std::fs::write(&path, expand(marker["raw"].as_str().unwrap(), table)).unwrap();
        set_mtime(&path, now - marker["ageMs"].as_f64().unwrap());
    }
    dir
}

use serde_json::Value;

fn now_of(golden: &Value) -> f64 {
    golden["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|case| case["mtimeAfterMs"].as_f64())
        .expect("a granted case")
}

#[tokio::test]
async fn every_marker_decides_as_nodes_lock_does() {
    let golden = lock_golden();
    let table = symbols();
    let now = now_of(&golden);
    let pid = std::process::id();
    for case in golden["scenarios"].as_array().unwrap() {
        let Some(granted) = case["granted"].as_bool() else {
            continue;
        };
        let name = case["name"].as_str().unwrap();
        let dir = root_with(&case["marker"], now, &table);
        let lease = acquire(dir.path(), now, pid, &Counter).await.unwrap();
        assert_eq!(lease.is_some(), granted, "{name}");
        let Some(lease) = lease else {
            continue;
        };
        assert_eq!(
            lease.prior.is_some(),
            case["priorKept"].as_bool().unwrap(),
            "{name}"
        );
        let path = dir.path().join(".consolidate-lock");
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            normalize(&after, &table),
            case["markerAfter"].as_str().unwrap(),
            "{name}"
        );
        assert!(after.contains(&lease.token), "{name}");
        assert!((mtime_ms(&path) - now).abs() < 2.0, "{name}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                format!("{mode:o}"),
                case["mode"].as_str().unwrap(),
                "{name}"
            );
        }

        // Success: the marker becomes `succeeded` with the lease's mtime and `.consolidated-at` appears.
        write_consolidated_at(dir.path(), Some(&lease))
            .await
            .unwrap();
        let succeeded = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            normalize(&succeeded, &table),
            case["successMarker"].as_str().unwrap(),
            "{name}"
        );
        assert!((mtime_ms(&path) - now).abs() < 2.0, "{name}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".consolidated-at")).unwrap(),
            case["consolidatedAt"].as_str().unwrap(),
            "{name}"
        );

        // Failure: a first lock goes away, a prior one is rewritten as `0` with its old mtime.
        let again = root_with(&case["marker"], now, &table);
        let second = acquire(again.path(), now, pid, &Counter)
            .await
            .unwrap()
            .unwrap();
        restore_after_failure(again.path(), &second).await.unwrap();
        let restored = again.path().join(".consolidate-lock");
        match case["restoredMarker"].as_str() {
            Some(text) => {
                assert_eq!(std::fs::read_to_string(&restored).unwrap(), text, "{name}");
                let aged = now - case["marker"]["ageMs"].as_f64().unwrap();
                assert!((mtime_ms(&restored) - aged).abs() < 2.0, "{name}");
            }
            None => assert!(!restored.exists(), "{name}"),
        }
    }
}

#[tokio::test]
async fn a_stale_owner_cannot_restore_or_complete_over_a_replacement() {
    let golden = lock_golden();
    let case = golden["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "a stale owner")
        .unwrap();
    let now = now_of(&golden);
    let dir = tempfile::tempdir().unwrap();
    let first = acquire(dir.path(), now, std::process::id(), &Counter)
        .await
        .unwrap()
        .unwrap();
    let path = dir.path().join(".consolidate-lock");
    let replacement = r#"{"pid":1,"token":"replacement","status":"running"}"#;
    std::fs::write(&path, replacement).unwrap();
    restore_after_failure(dir.path(), &first).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap() == replacement,
        case["restoreLeftReplacement"].as_bool().unwrap()
    );
    let error = write_consolidated_at(dir.path(), Some(&first))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), case["completion"].as_str().unwrap());
    assert_eq!(
        dir.path().join(".consolidated-at").exists(),
        case["consolidatedAtExists"].as_bool().unwrap()
    );
}

#[tokio::test]
async fn the_last_consolidation_is_the_markers_mtime() {
    let dir = tempfile::tempdir().unwrap();
    assert!(last_consolidated_at(dir.path()).await.unwrap() == 0.0);
    let path = dir.path().join(".consolidate-lock");
    std::fs::write(&path, "0").unwrap();
    set_mtime(&path, 1_700_000_000_000.0);
    let found = last_consolidated_at(dir.path()).await.unwrap();
    assert!((found - 1_700_000_000_000.0).abs() < 2.0);
}

#[tokio::test]
async fn a_failed_restore_lets_the_same_process_take_the_marker_again() {
    // specs/dream-lock-lease.md scenario 3. A live, fresh `running` marker blocks until its token is remembered as one whose
    // restore failed.
    let table = symbols();
    let now = 1_800_000_000_000.0;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".consolidate-lock");
    let marker = format!(
        r#"{{"pid":{},"token":"t-failed","status":"running"}}"#,
        table["$PARENT"]
    );
    std::fs::write(&path, marker).unwrap();
    set_mtime(&path, now - 1000.0);
    assert!(
        acquire(dir.path(), now, 1, &Counter)
            .await
            .unwrap()
            .is_none()
    );
    remember_failed("t-failed", &path);
    let lease = acquire(dir.path(), now, 1, &Counter).await.unwrap();
    assert!(lease.is_some());
    assert_eq!(
        lease.unwrap().prior.unwrap().token.as_deref(),
        Some("t-failed")
    );
}

#[tokio::test]
async fn a_remembered_token_of_another_marker_is_forgotten() {
    let table = symbols();
    let now = 1_800_000_000_000.0;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".consolidate-lock");
    // The remembered token is not the one on disk: it is dropped, and the fresh live marker still blocks.
    remember_failed("old-token", &path);
    let marker = format!(
        r#"{{"pid":{},"token":"other","status":"running"}}"#,
        table["$PARENT"]
    );
    std::fs::write(&path, marker).unwrap();
    set_mtime(&path, now - 1000.0);
    assert!(
        acquire(dir.path(), now, 1, &Counter)
            .await
            .unwrap()
            .is_none()
    );
    // And it stays forgotten: a marker that carries it again is not reclaimed.
    let again = format!(
        r#"{{"pid":{},"token":"old-token","status":"running"}}"#,
        table["$PARENT"]
    );
    std::fs::write(&path, again).unwrap();
    set_mtime(&path, now - 1000.0);
    assert!(
        acquire(dir.path(), now, 1, &Counter)
            .await
            .unwrap()
            .is_none()
    );
}
