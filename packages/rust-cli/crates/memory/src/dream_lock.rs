//! Fork (specs/fork-rust-project-memory.md, slice 5; specs/dream-lock-lease.md): the dream's lock marker, Node's
//! `core/src/memory/dream-lock.ts`.
//!
//! `<memory root>/.consolidate-lock` is one JSON marker, `{"pid":N,"token":"…","status":"running"}`, guarded by the directory lock
//! of `fs::lock` (`<file>.lock/owner-<token>.json`, the same name Node's `withFileLock` uses). Its mtime is the time of the last
//! consolidation, so the file stays after a run: success rewrites it as `succeeded` with the same mtime, failure restores the prior
//! marker as `0` with the prior mtime (or removes a first one). Node and Rust read and write the same file.

use std::io;
use std::path::Path;

use rust_cli_kernel_api::dream::DreamLease;

/// Node `MANUAL_COOLDOWN_MS`: a `succeeded` marker younger than this blocks.
pub const COOLDOWN_MS: f64 = 60.0 * 60.0 * 1000.0;
/// Node `RUNNING_LOCK_MAX_AGE_MS`: an unfinished marker of a live pid older than this is reclaimable (the pid may be reused).
pub const RUNNING_MAX_AGE_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Node `acquireDreamLock`: takes the marker, or None when a run holds it. `now_ms` is the clock of the age rules and the mtime of
/// the new marker; `pid` is written into it.
pub async fn acquire(memory_root: &Path, now_ms: f64, pid: u32) -> io::Result<Option<DreamLease>> {
    let _ = (memory_root, now_ms, pid);
    Ok(None)
}

/// Node `restoreDreamLockAfterFailure`. A failure to restore is remembered for the process, so the next acquire may take that
/// marker without waiting for its age.
pub async fn restore_after_failure(memory_root: &Path, lease: &DreamLease) -> io::Result<()> {
    let _ = (memory_root, lease);
    Ok(())
}

/// Node `writeDreamConsolidatedAt`: stamps the marker `succeeded` (an error when the owner changed) and writes `.consolidated-at`.
/// Without a lease only the file is written.
pub async fn write_consolidated_at(
    memory_root: &Path,
    lease: Option<&DreamLease>,
) -> io::Result<()> {
    let _ = (memory_root, lease);
    Ok(())
}

/// Node `readDreamLastConsolidatedAt`: the marker's mtime in milliseconds, 0 when there is none.
pub async fn last_consolidated_at(memory_root: &Path) -> io::Result<f64> {
    let _ = memory_root;
    Ok(0.0)
}

/// Test hook: the process remembers that restoring `token`'s marker failed.
#[cfg(test)]
pub(crate) fn remember_failed(token: &str, path: &Path) {
    let _ = (token, path);
}

#[cfg(test)]
#[path = "dream_lock_tests.rs"]
mod tests;
