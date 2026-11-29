//! Fork (specs/fork-rust-project-memory.md, slice 5): the per-run record of what a dream changed, Node's
//! `core/src/memory/dream-journal/` (`CONTRACT.md`).
//!
//! One JSON file per run under `<memory root>/.fork_dream-journal/`. A snapshot of a file is written before the tool that touches it
//! runs; `finalize` reads `after` from disk and drops the touches that changed nothing. Writes are atomic and serialized per root.
//! At most 30 runs and 10 skip rows are kept (skip rows go first). A file that does not parse is renamed aside, never overwritten.
//! Journal failures never fail the run: the caller turns an error into a log line.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Node `DREAM_JOURNAL_DIRECTORY_NAME`.
pub const DIRECTORY_NAME: &str = ".fork_dream-journal";
/// Node `DREAM_JOURNAL_RUN_LIMIT` and `DREAM_JOURNAL_SKIPPED_RUN_LIMIT`.
pub const RUN_LIMIT: usize = 30;
pub const SKIPPED_RUN_LIMIT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Scheduled,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Learned,
    Nothing,
    Skipped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Created,
    Updated,
    Deleted,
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

/// One open run. Cloning shares nothing: the handle owns the run it wrote.
pub struct RunHandle {
    root: PathBuf,
    run: tokio::sync::Mutex<Run>,
}

/// Node `beginDreamJournalRun`: settles any run left `running` (interrupted), writes this one, prunes.
pub async fn begin(root: &Path, trigger: Trigger, now_ms: i64) -> io::Result<RunHandle> {
    let _ = (trigger, now_ms);
    Ok(RunHandle {
        root: root.to_path_buf(),
        run: tokio::sync::Mutex::new(Run {
            id: String::new(),
            started_at: String::new(),
            finished_at: None,
            trigger: Trigger::Manual,
            outcome: Outcome::Running,
            reason_code: None,
            items: Vec::new(),
        }),
    })
}

impl RunHandle {
    pub async fn id(&self) -> String {
        self.run.lock().await.id.clone()
    }

    /// Records the pre-tool state of one memory file; idempotent per path, the first call counts.
    pub async fn snapshot_before_first_touch(&self, path: &Path) -> io::Result<()> {
        let _ = (&self.root, path);
        Ok(())
    }

    /// Reads `after` from disk, drops the no-op touches and writes the outcome. May run again to replace the outcome.
    pub async fn finalize(
        &self,
        status: Status,
        reason_code: Option<&str>,
        now_ms: i64,
    ) -> io::Result<Run> {
        let _ = (status, reason_code, now_ms);
        Ok(self.run.lock().await.clone())
    }
}

/// Node `recordDreamJournalSkip`.
pub async fn record_skip(
    root: &Path,
    trigger: Trigger,
    reason_code: &str,
    now_ms: i64,
) -> io::Result<Run> {
    let _ = (root, trigger, reason_code, now_ms);
    Err(io::Error::other("not implemented"))
}

/// Node `listDreamJournalRuns`: newest first, a file that does not parse is renamed aside and left out.
pub async fn list_runs(root: &Path, limit: usize) -> io::Result<Vec<Run>> {
    let _ = (root, limit);
    Ok(Vec::new())
}

/// Node `parseRun`: a run file is untrusted disk input, so every field is checked. None for anything Node refuses.
pub fn parse_run(raw: &str, expected_id: &str) -> Option<Run> {
    let _ = (raw, expected_id);
    None
}

/// The JSON of a run as Node's `JSON.stringify` writes it.
pub fn run_to_value(run: &Run) -> Value {
    let _ = run;
    Value::Null
}

#[cfg(test)]
#[path = "dream_journal_tests.rs"]
mod tests;
