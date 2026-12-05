//! Fork (specs/fork-rust-project-memory.md, slice 5): the per-run record of what a dream changed, Node's
//! `core/src/memory/dream-journal/` (`CONTRACT.md`).
//!
//! One JSON file per run under `<memory root>/.fork_dream-journal/`. A snapshot of a file is written before the tool that touches it
//! runs; `finalize` reads `after` from disk and drops the touches that changed nothing. Writes are atomic and serialized per root.
//! At most 30 runs and 10 skip rows are kept (skip rows go first). A file that does not parse is renamed aside, never overwritten.
//! Journal failures never fail the run: the caller turns an error into a log line.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use rust_cli_fs::{
    FileMode, NODE_RENAME_RETRY, ParentDir, TempName, WriteOptions, atomic_write, file_names,
    read_optional, remove_optional, rename,
};
use rust_cli_kernel_api::env_files::PathStyle;
use rust_cli_policy::memory_file::contained_relative;
use serde_json::{Map, Value, json};

use crate::extraction_prompt::iso_timestamp;
use crate::ids::IdSource;

/// Node `DREAM_JOURNAL_DIRECTORY_NAME`.
pub const DIRECTORY_NAME: &str = ".fork_dream-journal";
/// Node `DREAM_JOURNAL_RUN_LIMIT` and `DREAM_JOURNAL_SKIPPED_RUN_LIMIT`.
pub const RUN_LIMIT: usize = 30;
pub const SKIPPED_RUN_LIMIT: usize = 10;

const RUN_FILE_EXTENSION: &str = ".json";
const CORRUPT_MARKER: &str = ".corrupt-";
const WRITE: WriteOptions = WriteOptions {
    mode: FileMode::Private,
    temp_name: TempName::Hidden,
    parent: ParentDir::Create,
    rename_retry: NODE_RENAME_RETRY,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Scheduled,
    Manual,
}

impl Trigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
        }
    }

    fn of(text: &str) -> Option<Self> {
        match text {
            "scheduled" => Some(Self::Scheduled),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Learned,
    Nothing,
    Skipped,
    Failed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Learned => "learned",
            Self::Nothing => "nothing",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }

    fn of(text: &str) -> Option<Self> {
        match text {
            "running" => Some(Self::Running),
            "learned" => Some(Self::Learned),
            "nothing" => Some(Self::Nothing),
            "skipped" => Some(Self::Skipped),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Created,
    Updated,
    Deleted,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Deleted => "deleted",
        }
    }

    fn of(text: &str) -> Option<Self> {
        match text {
            "created" => Some(Self::Created),
            "updated" => Some(Self::Updated),
            "deleted" => Some(Self::Deleted),
            _ => None,
        }
    }
}

/// How a run ended, as the caller says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub action: Option<Action>,
    /// Relative to the memory root.
    pub file: String,
    /// The body before the run's first touch; None when the file did not exist.
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub trigger: Trigger,
    pub outcome: Outcome,
    pub reason_code: Option<String>,
    pub items: Vec<Item>,
}

type RootLock = Arc<tokio::sync::Semaphore>;

/// Node `journalQueues`: every read-modify-write of one root's run files goes through its lock, so a snapshot, a finalize and a
/// prune never interleave on the same file.
static QUEUES: LazyLock<Mutex<HashMap<PathBuf, RootLock>>> = LazyLock::new(Mutex::default);

fn queue(root: &Path) -> RootLock {
    QUEUES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(root.to_path_buf())
        .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1)))
        .clone()
}

fn directory(root: &Path) -> PathBuf {
    root.join(DIRECTORY_NAME)
}

fn run_path(root: &Path, id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(io::Error::other("Invalid dream journal run id"));
    }
    Ok(directory(root).join(format!("{id}{RUN_FILE_EXTENSION}")))
}

/// `/^[a-zA-Z0-9_-]{1,80}$/`.
fn valid_id(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// One open run. It owns the run it wrote.
pub struct RunHandle {
    root: PathBuf,
    ids: Arc<dyn IdSource>,
    run: Mutex<Run>,
    snapshots: Mutex<HashSet<String>>,
    /// Set inside the locked finalize, so snapshots queued before it still land. Once sealed, later snapshots are no-ops.
    sealed: AtomicBool,
}

/// Node `beginDreamJournalRun`: settles any run left `running` (interrupted), writes this one, prunes.
pub async fn begin(
    root: &Path,
    trigger: Trigger,
    now_ms: i64,
    ids: Arc<dyn IdSource>,
) -> io::Result<RunHandle> {
    let lock = queue(root);
    let _permit = lock.acquire().await.map_err(io::Error::other)?;
    // A run still marked running with the lock now free was interrupted (crash, kill). Settle it from disk so its applied changes
    // stay recorded and undoable.
    recover_interrupted(root, now_ms).await?;
    let run = Run {
        id: ids.next_id(),
        started_at: iso_timestamp(now_ms),
        finished_at: None,
        trigger,
        outcome: Outcome::Running,
        reason_code: None,
        items: Vec::new(),
    };
    persist(root, &run).await?;
    prune(root).await?;
    Ok(RunHandle {
        root: root.to_path_buf(),
        ids,
        run: Mutex::new(run),
        snapshots: Mutex::default(),
        sealed: AtomicBool::new(false),
    })
}

impl RunHandle {
    pub fn id(&self) -> String {
        self.current().id
    }

    /// Records the pre-tool state of one memory file; idempotent per path, the first call counts.
    pub async fn snapshot_before_first_touch(&self, path: &Path) -> io::Result<()> {
        let relative = contained_relative(
            style(),
            &self.root.to_string_lossy(),
            &path.to_string_lossy(),
        )
        .ok_or_else(|| {
            io::Error::other("Dream journal snapshot target is outside the memory root")
        })?;
        // The journal must never snapshot itself; a write into it is refused rather than recorded.
        if relative
            .split(['/', '\\'])
            .next()
            .is_some_and(|first| first.to_lowercase() == DIRECTORY_NAME)
        {
            return Err(io::Error::other(
                "Dream journal snapshot target is inside the journal directory",
            ));
        }
        let first = self
            .snapshots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(relative.clone());
        if !first {
            return Ok(());
        }
        let lock = queue(&self.root);
        let _permit = lock.acquire().await.map_err(io::Error::other)?;
        if self.sealed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let before = read_body(&self.root.join(&relative)).await?;
        // The root's permit serializes every writer of this run, so the copy cannot go stale.
        let mut run = self.current();
        run.items.push(Item {
            id: self.ids.next_id(),
            action: None,
            file: relative,
            before,
            after: None,
        });
        let written = persist(&self.root, &run).await;
        self.store(run);
        written
    }

    /// Reads `after` from disk, drops the no-op touches and writes the outcome. May run again to replace the outcome.
    pub async fn finalize(
        &self,
        status: Status,
        reason_code: Option<&str>,
        now_ms: i64,
    ) -> io::Result<Run> {
        let lock = queue(&self.root);
        let _permit = lock.acquire().await.map_err(io::Error::other)?;
        self.sealed.store(true, Ordering::SeqCst);
        let mut run = self.current();
        let written = finalize_locked(&self.root, &mut run, status, reason_code, now_ms).await;
        self.store(run.clone());
        written?;
        Ok(run)
    }

    fn current(&self) -> Run {
        self.run
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn store(&self, run: Run) {
        *self.run.lock().unwrap_or_else(PoisonError::into_inner) = run;
    }
}

fn style() -> PathStyle {
    if cfg!(windows) {
        PathStyle::Windows
    } else {
        PathStyle::Posix
    }
}

async fn read_body(path: &Path) -> io::Result<Option<String>> {
    Ok(read_optional(path)
        .await?
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

async fn finalize_locked(
    root: &Path,
    run: &mut Run,
    status: Status,
    reason_code: Option<&str>,
    now_ms: i64,
) -> io::Result<()> {
    for item in &mut run.items {
        item.after = read_body(&root.join(&item.file)).await?;
    }
    // A file touched and restored to its prior content (or created and deleted again) is not a change, so it is dropped rather
    // than recorded as an empty update.
    let items = std::mem::take(&mut run.items);
    run.items = items
        .into_iter()
        .filter_map(|mut item| {
            item.action = match (&item.before, &item.after) {
                (None, None) => None,
                (None, Some(_)) => Some(Action::Created),
                (Some(_), None) => Some(Action::Deleted),
                (Some(before), Some(after)) => (before != after).then_some(Action::Updated),
            };
            item.action.map(|_| item)
        })
        .collect();
    run.finished_at = Some(iso_timestamp(now_ms));
    run.outcome = match status {
        Status::Failed => Outcome::Failed,
        Status::Succeeded if run.items.is_empty() => Outcome::Nothing,
        Status::Succeeded => Outcome::Learned,
    };
    run.reason_code = reason_code.map(str::to_owned);
    persist(root, run).await
}

async fn recover_interrupted(root: &Path, now_ms: i64) -> io::Result<()> {
    for mut run in load_runs(root).await? {
        if run.outcome != Outcome::Running {
            continue;
        }
        // One unreadable interrupted run must not stop journaling for the next run; it stays "running" until the prune cap removes it.
        let _ = finalize_locked(root, &mut run, Status::Failed, Some("interrupted"), now_ms).await;
    }
    Ok(())
}

/// Node `recordDreamJournalSkip`.
pub async fn record_skip(
    root: &Path,
    trigger: Trigger,
    reason_code: &str,
    now_ms: i64,
    ids: &dyn IdSource,
) -> io::Result<Run> {
    let lock = queue(root);
    let _permit = lock.acquire().await.map_err(io::Error::other)?;
    let stamp = iso_timestamp(now_ms);
    let run = Run {
        id: ids.next_id(),
        started_at: stamp.clone(),
        finished_at: Some(stamp),
        trigger,
        outcome: Outcome::Skipped,
        reason_code: Some(reason_code.to_owned()),
        items: Vec::new(),
    };
    persist(root, &run).await?;
    prune(root).await?;
    Ok(run)
}

/// Node `listDreamJournalRuns`: newest first, a file that does not parse is renamed aside and left out.
pub async fn list_runs(root: &Path, limit: usize) -> io::Result<Vec<Run>> {
    let lock = queue(root);
    let _permit = lock.acquire().await.map_err(io::Error::other)?;
    let mut runs = load_runs(root).await?;
    runs.truncate(limit);
    Ok(runs)
}

async fn persist(root: &Path, run: &Run) -> io::Result<()> {
    let path = run_path(root, &run.id)?;
    let text = run_to_value(run).to_string();
    atomic_write(&path, text.as_bytes(), WRITE).await
}

/// Skip rows are capped on their own so a run of "no new turns" slots cannot push out real results. Total overflow then evicts skip
/// rows (oldest first) before any learned, nothing or failed run.
async fn prune(root: &Path) -> io::Result<()> {
    let runs = load_runs(root).await?; // newest first
    let mut victims: Vec<String> = runs
        .iter()
        .filter(|run| run.outcome == Outcome::Skipped)
        .skip(SKIPPED_RUN_LIMIT)
        .map(|run| run.id.clone())
        .collect();
    let remaining: Vec<&Run> = runs
        .iter()
        .filter(|run| !victims.contains(&run.id))
        .collect();
    if remaining.len() > RUN_LIMIT {
        let excess = remaining.len() - RUN_LIMIT;
        let (skipped, others): (Vec<&Run>, Vec<&Run>) = remaining
            .into_iter()
            .rev()
            .partition(|run| run.outcome == Outcome::Skipped);
        victims.extend(
            skipped
                .into_iter()
                .chain(others)
                .take(excess)
                .map(|run| run.id.clone()),
        );
    }
    for id in victims {
        remove_optional(&run_path(root, &id)?).await?;
    }
    Ok(())
}

async fn load_runs(root: &Path) -> io::Result<Vec<Run>> {
    let mut runs: Vec<(i64, Run)> = Vec::new();
    for name in file_names(&directory(root)).await? {
        let Some(id) = name.strip_suffix(RUN_FILE_EXTENSION) else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        if let Some(run) = read_run_file(root, id).await? {
            let started = parse_date_ms(&run.started_at).unwrap_or(0);
            runs.push((started, run));
        }
    }
    // Newest first; `sort_by` is stable like JS `sort`.
    runs.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    Ok(runs.into_iter().map(|(_, run)| run).collect())
}

async fn read_run_file(root: &Path, id: &str) -> io::Result<Option<Run>> {
    let path = run_path(root, id)?;
    let Some(bytes) = read_optional(&path).await? else {
        return Ok(None);
    };
    if let Some(run) = parse_run(&String::from_utf8_lossy(&bytes), id) {
        return Ok(Some(run));
    }
    // Keep the bytes for diagnosis; a fresh record for this id is never written over them.
    // Node's suffix is random; any text that is not the name of a run works, and the bytes' own hash cannot collide with a
    // different corrupt body of the same run id.
    let suffix = rust_cli_base::hash::short_id(&String::from_utf8_lossy(&bytes));
    let aside = directory(root).join(format!("{id}{RUN_FILE_EXTENSION}{CORRUPT_MARKER}{suffix}"));
    rename(&path, &aside).await?;
    Ok(None)
}

/// JS `Date.parse` for the ISO forms the journal writes (`YYYY-MM-DD`, optionally `THH:mm[:ss[.fff]]` with `Z` or an offset), in
/// milliseconds since the epoch. None for anything else, which Node's `isIsoTimestamp` would refuse for a nonsense string.
fn parse_date_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = text.get(from..from + len)?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    if bytes.len() < 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut ms = rust_cli_base::civil::days_from_civil(
        year,
        u32::try_from(month).ok()?,
        u32::try_from(day).ok()?,
    ) * 86_400_000;
    let mut at = 10;
    if bytes.len() > at {
        if bytes[at] != b'T' || bytes.get(at + 3) != Some(&b':') {
            return None;
        }
        let (hour, minute) = (digits(at + 1, 2)?, digits(at + 4, 2)?);
        if hour > 24 || minute > 59 {
            return None;
        }
        ms += hour * 3_600_000 + minute * 60_000;
        at += 6;
        if bytes.get(at) == Some(&b':') {
            let second = digits(at + 1, 2)?;
            if second > 59 {
                return None;
            }
            ms += second * 1000;
            at += 3;
            if bytes.get(at) == Some(&b'.') {
                let start = at + 1;
                let mut end = start;
                while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                }
                if end == start {
                    return None;
                }
                let fraction = &text[start..end.min(start + 3)];
                ms += fraction.parse::<i64>().ok()?
                    * 10_i64.pow(3 - u32::try_from(fraction.len()).ok()?);
                at = end;
            }
        }
        match text.get(at..)? {
            "" | "Z" => {}
            offset
                if offset.len() == 6
                    && matches!(offset.as_bytes()[0], b'+' | b'-')
                    && offset.as_bytes()[3] == b':' =>
            {
                // Bytes, not str slices: the text is untrusted disk input and a multi-byte character may sit inside the offset.
                let (hours, minutes) = (digits(at + 1, 2)?, digits(at + 4, 2)?);
                let sign = if offset.as_bytes()[0] == b'-' { -1 } else { 1 };
                ms -= sign * (hours * 3_600_000 + minutes * 60_000);
            }
            _ => return None,
        }
    }
    Some(ms)
}

fn string_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// Node `parseRun`: a run file is untrusted disk input, so every field is checked. None for anything Node refuses.
pub fn parse_run(raw: &str, expected_id: &str) -> Option<Run> {
    let value: Value = serde_json::from_str(raw).ok()?;
    if !value.is_object() || string_of(&value, "id") != Some(expected_id) {
        return None;
    }
    let started_at = string_of(&value, "startedAt").filter(|text| parse_date_ms(text).is_some())?;
    let finished_at = match value.get("finishedAt") {
        None => None,
        Some(Value::String(text)) if parse_date_ms(text).is_some() => Some(text.clone()),
        Some(_) => return None,
    };
    let trigger = Trigger::of(string_of(&value, "trigger")?)?;
    let outcome = Outcome::of(string_of(&value, "outcome")?)?;
    let reason_code = match value.get("reasonCode") {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return None,
    };
    let items = value
        .get("items")?
        .as_array()?
        .iter()
        .map(parse_item)
        .collect::<Option<Vec<_>>>()?;
    Some(Run {
        id: expected_id.to_owned(),
        started_at: started_at.to_owned(),
        finished_at,
        trigger,
        outcome,
        reason_code,
        items,
    })
}

fn parse_item(value: &Value) -> Option<Item> {
    if !value.is_object() {
        return None;
    }
    let id = string_of(value, "id")?.to_owned();
    let file = string_of(value, "file")
        .filter(|file| !file.is_empty())?
        .to_owned();
    let action = match value.get("action") {
        None => None,
        Some(Value::String(text)) => Some(Action::of(text)?),
        Some(_) => return None,
    };
    Some(Item {
        id,
        action,
        file,
        before: parse_snapshot(value.get("before"))?,
        after: parse_snapshot(value.get("after"))?,
    })
}

/// The outer None is an invalid snapshot (including a missing key), the inner None is "file absent".
fn parse_snapshot(value: Option<&Value>) -> Option<Option<String>> {
    match value? {
        Value::Null => Some(None),
        object @ Value::Object(_) => Some(Some(string_of(object, "content")?.to_owned())),
        _ => None,
    }
}

/// The JSON of a run as Node's `JSON.stringify` writes it (the same keys; Node's reader ignores their order).
pub fn run_to_value(run: &Run) -> Value {
    let mut fields = Map::new();
    fields.insert("id".to_owned(), json!(run.id));
    fields.insert("startedAt".to_owned(), json!(run.started_at));
    if let Some(finished) = &run.finished_at {
        fields.insert("finishedAt".to_owned(), json!(finished));
    }
    fields.insert("trigger".to_owned(), json!(run.trigger.as_str()));
    fields.insert("outcome".to_owned(), json!(run.outcome.as_str()));
    if let Some(reason) = &run.reason_code {
        fields.insert("reasonCode".to_owned(), json!(reason));
    }
    let snapshot = |body: &Option<String>| match body {
        Some(content) => json!({ "content": content }),
        None => Value::Null,
    };
    let items: Vec<Value> = run
        .items
        .iter()
        .map(|item| {
            let mut entry = Map::new();
            entry.insert("id".to_owned(), json!(item.id));
            if let Some(action) = item.action {
                entry.insert("action".to_owned(), json!(action.as_str()));
            }
            entry.insert("file".to_owned(), json!(item.file));
            entry.insert("before".to_owned(), snapshot(&item.before));
            entry.insert("after".to_owned(), snapshot(&item.after));
            Value::Object(entry)
        })
        .collect();
    fields.insert("items".to_owned(), Value::Array(items));
    Value::Object(fields)
}

#[cfg(test)]
#[path = "dream_journal_tests.rs"]
mod tests;
