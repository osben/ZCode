#![allow(
    clippy::disallowed_methods,
    reason = "test: prepares a temporary directory with the standard library"
)]

use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::extraction_golden::{GoldenEntry, ManifestCase, golden};
use crate::extraction_prompt::format_manifest;

fn materialize(case: &ManifestCase) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("root");
    fs::create_dir_all(&root).expect("root");
    for file in &case.files {
        let target = root.join(&file.path);
        fs::create_dir_all(target.parent().expect("parent")).expect("parents");
        if let Some(link) = &file.symlink_to {
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, &target).expect("symlink");
            #[cfg(not(unix))]
            let _ = link;
            continue;
        }
        fs::write(&target, file.content.clone().unwrap_or_default()).expect("write");
        let when =
            UNIX_EPOCH + Duration::from_millis(u64::try_from(file.mtime_ms).expect("positive"));
        fs::File::options()
            .write(true)
            .open(&target)
            .expect("open")
            .set_modified(when)
            .expect("mtime");
    }
    dir
}

#[tokio::test]
async fn every_manifest_case_equals_nodes_scan() {
    for case in golden().manifest_cases {
        let dir = materialize(&case);
        let mut scan = dir.path().join("root");
        if let Some(sub) = &case.scan_root {
            scan = scan.join(sub);
        }
        let found = scan_manifest(&scan).await;
        let expected: Vec<_> = case.expected.iter().map(GoldenEntry::entry).collect();
        if cfg!(unix) {
            assert_eq!(found, expected, "{}", case.name);
            assert_eq!(format_manifest(&found), case.formatted, "{}", case.name);
        } else {
            // The symlink entries only exist on Unix.
            assert!(found.len() <= expected.len(), "{}", case.name);
        }
    }
}

#[tokio::test]
async fn an_unreadable_listing_gives_an_empty_manifest() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("a-file");
    fs::write(&file, "x").expect("write");
    assert!(scan_manifest(&file).await.is_empty());
}
