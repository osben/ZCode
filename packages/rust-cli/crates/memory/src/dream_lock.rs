//! Fork (specs/fork-rust-project-memory.md, slice 5; specs/dream-lock-lease.md): the dream's lock marker, Node's
//! `core/src/memory/dream-lock.ts`.
//!
//! `<memory root>/.consolidate-lock` is one JSON marker, `{"pid":N,"token":"…","status":"running"}`, guarded by the directory lock
//! of `fs::lock` (`<file>.lock/owner-<token>.json`, the same name Node's `withFileLock` uses). Its mtime is the time of the last
//! consolidation, so the file stays after a run: success rewrites it as `succeeded` with the same mtime, failure restores the prior
//! marker as `0` with the prior mtime (or removes a first one). Node and Rust read and write the same file.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rust_cli_fs::{
    FileMode, LockOptions, NODE_RENAME_RETRY, ParentDir, TempName, WriteOptions, atomic_write,
    file_modified, read_optional, remove_optional, set_file_modified, with_file_lock,
};
use rust_cli_kernel_api::dream::{DreamLease, PriorMarker};
use serde_json::{Map, Value};

use crate::ids::IdSource;
use crate::js::trim_js;

const LOCK_FILE: &str = ".consolidate-lock";
const SUCCESS_FILE: &str = ".consolidated-at";
/// Node `MANUAL_COOLDOWN_MS`: a `succeeded` marker younger than this blocks.
pub const COOLDOWN_MS: f64 = 60.0 * 60.0 * 1000.0;
/// Node `RUNNING_LOCK_MAX_AGE_MS`: an unfinished marker of a live pid older than this is reclaimable (the pid may be reused).
pub const RUNNING_MAX_AGE_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
/// Node `atomicWritePrivateTextFile`: hidden temp file, 0600.
const PRIVATE_WRITE: WriteOptions = WriteOptions {
    mode: FileMode::Private,
    temp_name: TempName::Hidden,
    parent: ParentDir::Create,
    rename_retry: NODE_RENAME_RETRY,
};
const PLAIN_WRITE: WriteOptions = WriteOptions {
    mode: FileMode::Default,
    temp_name: TempName::Visible,
    parent: ParentDir::Create,
    rename_retry: NODE_RENAME_RETRY,
};

/// Node `failedDreamLockTokens`: process wide, token to the marker path whose restore failed. Such a marker may be taken by the
/// next acquire without waiting for its age.
static FAILED: LazyLock<Mutex<HashMap<String, PathBuf>>> = LazyLock::new(Mutex::default);

fn failed() -> std::sync::MutexGuard<'static, HashMap<String, PathBuf>> {
    FAILED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What Node's `Marker` says about the file's text, reduced to the facts the rules read.
#[derive(Default)]
struct Marker {
    /// JS truthiness of `marker.pid`.
    pid_truthy: bool,
    /// `isLive(marker.pid)`: a safe integer above 1 whose process exists (a permission error counts as existing).
    pid_live: bool,
    token: Option<String>,
    succeeded: bool,
}

struct Stored {
    raw: String,
    mtime_ms: f64,
    marker: Marker,
}

/// JS `Number(text)` for the legacy markers (a bare pid): decimal and exponent forms, `0x`, `0o`, `0b`, `Infinity`, empty is 0.
fn js_number(text: &str) -> f64 {
    let text = trim_js(text);
    if text.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |value| value as f64);
        }
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let plain = text
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'));
    if plain {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

fn is_live(pid: f64) -> bool {
    let safe = pid.is_finite() && pid.fract() == 0.0 && pid.abs() <= 9_007_199_254_740_991.0;
    safe && pid > 1.0 && u32::try_from(pid as i64).is_ok_and(rust_cli_fs::process_alive)
}

fn legacy(raw: &str) -> Marker {
    let pid = js_number(raw);
    Marker {
        pid_truthy: pid != 0.0 && !pid.is_nan(),
        pid_live: is_live(pid),
        ..Marker::default()
    }
}

fn parse_marker(raw: &str) -> Marker {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(fields)) => {
            let (pid_truthy, pid_live) = match fields.get("pid") {
                Some(Value::Number(number)) => {
                    let pid = number.as_f64().unwrap_or(f64::NAN);
                    (pid != 0.0 && !pid.is_nan(), is_live(pid))
                }
                Some(Value::String(text)) => (!text.is_empty(), false),
                Some(Value::Bool(truthy)) => (*truthy, false),
                Some(Value::Array(_) | Value::Object(_)) => (true, false),
                Some(Value::Null) | None => (false, false),
            };
            Marker {
                pid_truthy,
                pid_live,
                token: fields
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                succeeded: fields.get("status").and_then(Value::as_str) == Some("succeeded"),
            }
        }
        // An array is an object to JS and has none of the fields.
        Ok(Value::Array(_)) => Marker::default(),
        Ok(_) | Err(_) => legacy(raw),
    }
}

fn millis(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

fn at_millis(ms: f64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs_f64(ms.max(0.0) / 1000.0)
}

async fn read_marker(path: &Path) -> io::Result<Option<Stored>> {
    let Some(bytes) = read_optional(path).await? else {
        return Ok(None);
    };
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    let mtime_ms = file_modified(path).await?.map_or(0.0, millis);
    let marker = parse_marker(&raw);
    Ok(Some(Stored {
        raw,
        mtime_ms,
        marker,
    }))
}

/// The marker's text as Node's `JSON.stringify({pid, token, status: "running"})` writes it.
fn running_marker(pid: u32, token: &str) -> String {
    let token = serde_json::to_string(token).unwrap_or_default();
    format!("{{\"pid\":{pid},\"token\":{token},\"status\":\"running\"}}")
}

/// Node `acquireDreamLock`: takes the marker, or None when a run holds it. `now_ms` is the clock of the age rules and the mtime of
/// the new marker; `pid` is written into it.
pub async fn acquire(
    memory_root: &Path,
    now_ms: f64,
    pid: u32,
    ids: &dyn IdSource,
) -> io::Result<Option<DreamLease>> {
    let path = memory_root.join(LOCK_FILE);
    with_file_lock(&path, &LockOptions::default(), async || {
        let prior = read_marker(&path).await?;
        let prior_token = prior
            .as_ref()
            .and_then(|stored| stored.marker.token.clone());
        let restore_failed = {
            let mut table = failed();
            table.retain(|token, failed_path| {
                *failed_path != path || prior_token.as_deref() == Some(token.as_str())
            });
            prior_token
                .as_deref()
                .is_some_and(|token| table.contains_key(token))
        };
        if let Some(stored) = &prior {
            let age = now_ms - stored.mtime_ms;
            let fresh = age < COOLDOWN_MS;
            let blocked = if stored.marker.succeeded {
                fresh
            } else {
                stored.marker.pid_live && age < RUNNING_MAX_AGE_MS
            };
            if !restore_failed && blocked {
                return Ok(None);
            }
            // A legacy writer may have created the file but not published its pid yet.
            if !restore_failed && !stored.marker.pid_truthy && trim_js(&stored.raw) != "0" && fresh
            {
                return Ok(None);
            }
        }
        let token = ids.next_id();
        atomic_write(&path, running_marker(pid, &token).as_bytes(), PRIVATE_WRITE).await?;
        set_file_modified(&path, at_millis(now_ms)).await?;
        if let Some(prior_token) = &prior_token {
            failed().remove(prior_token);
        }
        Ok::<_, io::Error>(Some(DreamLease {
            token,
            prior: prior.map(|stored| PriorMarker {
                mtime_ms: stored.mtime_ms,
                token: stored.marker.token,
            }),
        }))
    })
    .await
}

/// Node `restoreDreamLockAfterFailure`. A failure to restore is remembered for the process, so the next acquire may take that
/// marker without waiting for its age.
pub async fn restore_after_failure(memory_root: &Path, lease: &DreamLease) -> io::Result<()> {
    let path = memory_root.join(LOCK_FILE);
    let done = with_file_lock(&path, &LockOptions::default(), async || {
        let current = read_marker(&path).await?;
        if current.and_then(|stored| stored.marker.token).as_deref() != Some(lease.token.as_str()) {
            return Ok(());
        }
        let Some(prior) = &lease.prior else {
            // Node `unlink`: a missing file is an error here as well.
            return remove_marker(&path).await;
        };
        // Restore the prior cursor as abandoned, never as a live owner of a failed attempt.
        atomic_write(&path, b"0", PRIVATE_WRITE).await?;
        set_file_modified(&path, at_millis(prior.mtime_ms)).await
    })
    .await;
    if done.is_err() {
        failed().insert(lease.token.clone(), path);
    }
    done
}

async fn remove_marker(path: &Path) -> io::Result<()> {
    if read_optional(path).await?.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the dream lock marker is gone",
        ));
    }
    remove_optional(path).await
}

/// Node `writeDreamConsolidatedAt`: stamps the marker `succeeded` (an error when the owner changed) and writes `.consolidated-at`.
/// Without a lease only the file is written.
pub async fn write_consolidated_at(
    memory_root: &Path,
    lease: Option<&DreamLease>,
) -> io::Result<()> {
    rust_cli_fs::create_dir_all(memory_root).await?;
    let success = memory_root.join(SUCCESS_FILE);
    let Some(lease) = lease else {
        return atomic_write(&success, b"", PLAIN_WRITE).await;
    };
    let path = memory_root.join(LOCK_FILE);
    with_file_lock(&path, &LockOptions::default(), async || {
        let current = read_marker(&path).await?;
        let Some(current) =
            current.filter(|stored| stored.marker.token.as_deref() == Some(lease.token.as_str()))
        else {
            return Err(io::Error::other(
                "Dream lock owner changed before completion",
            ));
        };
        // `{...current.marker, status: "succeeded"}`: the keys keep their order, `status` is replaced in place or appended.
        let mut fields: Map<String, Value> = match serde_json::from_str(&current.raw) {
            Ok(Value::Object(fields)) => fields,
            _ => Map::new(),
        };
        fields.insert("status".to_owned(), Value::String("succeeded".to_owned()));
        let text = serde_json::to_string(&Value::Object(fields)).unwrap_or_default();
        atomic_write(&path, text.as_bytes(), PRIVATE_WRITE).await?;
        set_file_modified(&path, at_millis(current.mtime_ms)).await?;
        atomic_write(&success, b"", PLAIN_WRITE).await
    })
    .await
}

/// Node `readDreamLastConsolidatedAt`: the marker's mtime in milliseconds, 0 when there is none.
pub async fn last_consolidated_at(memory_root: &Path) -> io::Result<f64> {
    Ok(read_marker(&memory_root.join(LOCK_FILE))
        .await?
        .map_or(0.0, |stored| stored.mtime_ms))
}

/// Test hook: the process remembers that restoring `token`'s marker failed.
#[cfg(test)]
pub(crate) fn remember_failed(token: &str, path: &Path) {
    failed().insert(token.to_owned(), path.to_path_buf());
}

// The tests name a parent process id and run `sh`, so they are Unix only.
#[cfg(all(test, unix))]
#[path = "dream_lock_tests.rs"]
mod tests;
