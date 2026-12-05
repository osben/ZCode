//! Fork: background shell commands in the snapshot `backgroundWorks` (Node `product-projection.ts`
//! `onBackgroundTaskLifecycle` for `kind: "bash"`; specs/fork-rust-agent-parity.md).
//!
//! The kernel's background ledger (`SessionHandle::background_tasks`) owns the running commands; the adapter re-reads
//! it after the events that can change it ([`super::Projection::background_table`]). The ledger lists running commands
//! only, so the projection keeps an ended command itself, as Node's tracker does: the entry stays in start order with
//! its end state and a `resultSummary` until the Activity boundary folds it (specs/fork-rust-background-and-context-usage.md).

use std::collections::HashMap;

use rust_cli_kernel_api::env_shell::BackgroundStatus;
use rust_cli_kernel_api::manage::{BackgroundEntry, BackgroundKind};
use rust_cli_kernel_api::workflow_run::{BackgroundRunStatus, BackgroundRunWork};
use serde_json::{Map, Value, json};

use super::{Projection, tool_key};

/// Node `BackgroundWorkSummary.resultSummary` is `.max(4096)` in JS string units (UTF-16 code units).
const RESULT_SUMMARY_UNITS: usize = 4096;

/// Fork: what the session read about a command the ledger no longer lists as running (`Live::shell_deltas`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellEnd {
    /// The terminal status the output read reported, when the ledger still knew the command.
    pub status: Option<BackgroundStatus>,
    /// The tail of the command's output file.
    pub tail: Option<String>,
}

/// Node `BackgroundWorkSummary.status` of a runtime terminal status: `completed` waits as `resultPending`.
fn summary_status(status: &str) -> &'static str {
    match status {
        "completed" => "resultPending",
        "killed" | "stopped" | "cancelled" => "cancelled",
        _ => "failed",
    }
}

/// The last [`RESULT_SUMMARY_UNITS`] UTF-16 units of `text`, cut on a character boundary; None when empty.
fn result_summary(text: &str) -> Option<String> {
    let mut units = 0;
    let mut start = text.len();
    for (at, ch) in text.char_indices().rev() {
        units += ch.len_utf16();
        if units > RESULT_SUMMARY_UNITS {
            break;
        }
        start = at;
    }
    Some(&text[start..])
        .filter(|tail| !tail.is_empty())
        .map(str::to_owned)
}

/// The Bash result text of a backgrounded command (`tools` `bash_output.rs`); the id ends at the period.
const BACKGROUND_PREFIX: &str = "Command running in background with ID: ";
const MOVED_MARKER: &str = "moved to the background (ID: ";

#[derive(Debug, Clone, Default)]
pub(super) struct Shells {
    /// The commands as `backgroundWorks` items, in start order: running ones and, kept in their slot, ended ones.
    pub(super) works: Vec<Value>,
    /// Fork (9.52): the live dynamic workflow runs as `backgroundWorks` items, after the commands.
    pub(super) runs: Vec<Value>,
    /// Fork (project memory, slice 5): the session's `/dream` entry, from the actor's `DreamWork` events (Node's
    /// `BackgroundTaskStarted/Updated/Completed` with `taskKind: "dream"`), after the workflow runs.
    pub(super) dreams: Vec<Value>,
    /// The Bash call's `description` of each backgrounded command (Node's work title).
    titles: HashMap<String, String>,
    /// Fork: the terminal status each background command's notification reported (`completed`, `failed`,
    /// `killed`): the detail pane still reads its output after the ledger forgets it.
    ended: HashMap<String, String>,
    /// Fork: the `<output-file>` each background command's notification named: the detail pane's output path after
    /// the ledger forgets the command.
    outputs: HashMap<String, String>,
}

impl Projection {
    /// A Bash call that went to the background: remember its description as the work's title.
    pub(super) fn remember_shell_title(&mut self, tool_use: &str, text: &str) {
        // A launch reads "...with ID: X."; a command moved there later (timeout, a message that
        // arrived while it ran) reads "...moved to the background (ID: X)...".
        let task = if let Some(rest) = text.strip_prefix(BACKGROUND_PREFIX) {
            rest.split('.').next()
        } else if text.contains(MOVED_MARKER) {
            text.split_once(MOVED_MARKER)
                .and_then(|(_, rest)| rest.split(')').next())
        } else {
            None
        };
        let Some(task) = task.map(str::trim).filter(|task| !task.is_empty()) else {
            return;
        };
        let Some(&at) = self.index.get(&tool_key(tool_use)) else {
            return;
        };
        let description = self.rows[at]
            .get("input")
            .and_then(|input| input["description"].as_str())
            .map(str::trim)
            .filter(|description| !description.is_empty());
        if let Some(description) = description {
            self.shells
                .titles
                .insert(task.to_owned(), description.to_owned());
        }
    }

    /// Fork: remember the terminal statuses and output files a notification message reports.
    pub(super) fn remember_notified(&mut self, text: &str) {
        self.shells
            .ended
            .extend(super::background_result::notified_statuses(text));
        self.shells
            .outputs
            .extend(super::background_result::notified_outputs(text));
    }

    /// Fork: a background work's notice reached the session (`KernelEvent::BackgroundWork`). The status is known
    /// here, before the notification message is committed and the ledger acks it, so the detail pane never reads the
    /// gap between the two as an unknown command.
    pub(super) fn remember_ended(&mut self, work: &str, status: BackgroundStatus) {
        if status != BackgroundStatus::Running {
            self.shells
                .ended
                .insert(work.to_owned(), status.as_str().to_owned());
        }
    }

    /// Fork: the terminal status the notification of background command `task` reported.
    pub fn notified_status(&self, task: &str) -> Option<&str> {
        self.shells.ended.get(task).map(String::as_str)
    }

    /// Fork: the output file the notification of background command `task` named.
    pub fn notified_output(&self, task: &str) -> Option<&str> {
        self.shells.outputs.get(task).map(String::as_str)
    }

    /// The snapshot `backgroundWorks`: shell commands, then workflow runs, then background subagents.
    /// Fork (specs/fork-rust-activity-summary.md): the snapshot `subagents` manifest, for the Activity boundary.
    pub(crate) fn subagents_value(&self) -> Value {
        self.subagents.manifest.to_value()
    }

    pub(crate) fn background_works_value(&self) -> Value {
        Value::Array(
            self.shells
                .works
                .iter()
                .chain(&self.shells.runs)
                .chain(&self.shells.dreams)
                .chain(&self.subagents.works)
                .cloned()
                .collect(),
        )
    }

    /// Fork (slice 5): the dream's entry changed. A completed dream waits as `resultPending` (Node maps the event status as it
    /// does a task's), has no result summary, and keeps its place in start order. Returns whether the list changed.
    pub(super) fn dream_work(&mut self, work: &rust_cli_kernel_api::dream::DreamWork) -> bool {
        use rust_cli_kernel_api::dream::DreamStatus;
        let status = match work.status {
            DreamStatus::Running => "running",
            DreamStatus::Completed => "resultPending",
            DreamStatus::Failed => "failed",
            DreamStatus::Cancelled => "cancelled",
        };
        let mut item = json!({
            "workId": work.id,
            "kind": "dream",
            "title": work.title,
            "status": status,
            "startedAt": work.started_at_ms,
            "cancellable": work.cancellable,
            "anchorRowId": Value::Null,
        });
        if let Some(ended) = work.ended_at_ms {
            item["endedAt"] = json!(ended);
        }
        match self
            .shells
            .dreams
            .iter_mut()
            .find(|existing| existing["workId"] == work.id.as_str())
        {
            Some(existing) if *existing == item => false,
            Some(existing) => {
                *existing = item;
                true
            }
            None => {
                self.shells.dreams.push(item);
                true
            }
        }
    }

    /// Fork: the works the activity boundary reads (specs/fork-rust-background-and-context-usage.md rule 7). A command
    /// whose end event came in the same batch as the real user input is still `running` in the table until the deferred
    /// ledger refresh; its reported end counts here so the boundary folds it.
    pub(crate) fn boundary_works_value(&self) -> Value {
        let mut works = self.background_works_value();
        if let Some(items) = works.as_array_mut() {
            for work in items.iter_mut().filter(|work| work["status"] == "running") {
                let ended = work["workId"]
                    .as_str()
                    .and_then(|id| self.shells.ended.get(id));
                if let Some(status) = ended {
                    work["status"] = json!(summary_status(status));
                }
            }
        }
        works
    }

    /// Fork: the kernel's background ledger was re-read, without runs (the commands and the subagents only). A test
    /// helper: the session's refresh always reads the runs too (`background_table`).
    #[cfg(test)]
    pub fn shell_table(&mut self, entries: &[BackgroundEntry], now: u64) -> Vec<Value> {
        self.background_table(entries, &[], &HashMap::new(), now)
    }

    /// Fork: the commands the list shows as running that the ledger no longer lists as running. They ended since the
    /// last read; the session reads their output tail once ([`ShellEnd`]) before [`Self::background_table`].
    pub fn vanished_shells(&self, entries: &[BackgroundEntry]) -> Vec<String> {
        self.shells
            .works
            .iter()
            .filter(|work| work["status"] == "running")
            .filter_map(|work| work["workId"].as_str())
            .filter(|id| {
                !entries.iter().any(|entry| {
                    entry.id == *id
                        && matches!(entry.kind, BackgroundKind::Shell | BackgroundKind::Monitor)
                        && entry.status == BackgroundStatus::Running
                })
            })
            .map(str::to_owned)
            .collect()
    }

    /// Fork (9.52): the kernel's background ledger and the session's live workflow runs were re-read. Returns the
    /// `backgroundWorks` patch when the commands (running or ended) or the runs changed. A run keeps its first start
    /// time; `ends` has the output read of each command [`Self::vanished_shells`] named.
    pub fn background_table(
        &mut self,
        entries: &[BackgroundEntry],
        runs: &[BackgroundRunWork],
        ends: &HashMap<String, ShellEnd>,
        now: u64,
    ) -> Vec<Value> {
        let run_works: Vec<Value> = runs
            .iter()
            .map(|run| {
                let started = self
                    .shells
                    .runs
                    .iter()
                    .find(|work| work["workId"] == run.run_id.as_str())
                    .and_then(|work| work["startedAt"].as_u64())
                    .unwrap_or_else(|| u64::try_from(run.started_at_ms).unwrap_or(0));
                // Node's tracker entry: an ended run keeps its row with `endedAt` and is no longer cancellable (9.65,
                // closes 911).
                let mut work = json!({
                    "workId": run.run_id.as_str(),
                    "kind": "workflow",
                    "title": run.title,
                    "status": run.status.as_str(),
                    "startedAt": started,
                    "cancellable": run.status == BackgroundRunStatus::Running,
                    "anchorRowId": Value::Null,
                });
                if let Some(ended) = run.ended_at_ms {
                    work["endedAt"] = json!(u64::try_from(ended).unwrap_or(0));
                }
                work
            })
            .collect();
        let previous = &self.shells.works;
        let is_shell = |entry: &&BackgroundEntry| {
            matches!(entry.kind, BackgroundKind::Shell | BackgroundKind::Monitor)
        };
        let running: HashMap<&str, &BackgroundEntry> = entries
            .iter()
            .filter(is_shell)
            .filter(|entry| entry.status == BackgroundStatus::Running)
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        let terminal: HashMap<&str, &BackgroundEntry> = entries
            .iter()
            .filter(is_shell)
            .filter(|entry| entry.status != BackgroundStatus::Running)
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        let running_work = |entry: &BackgroundEntry, started: Option<u64>| {
            let title = self
                .shells
                .titles
                .get(&entry.id)
                .map(String::as_str)
                .or(Some(entry.description.trim()).filter(|text| !text.is_empty()))
                .unwrap_or(&entry.id);
            json!({
                "workId": entry.id,
                "kind": "bash",
                "title": title,
                "status": "running",
                "startedAt": started.unwrap_or(now),
                "cancellable": true,
                "anchorRowId": Value::Null,
            })
        };
        // Node `onBackgroundTaskLifecycle` for a terminal status: the first observation sets `endedAt` and the result
        // summary; the item is not rewritten afterwards. The status comes from the notice (`BackgroundWork` or the
        // notification text), then the output read, then the ledger entry; an unknown end reads as Node's `lost`.
        let ended_work = |mut work: Value, entry: Option<&BackgroundEntry>| {
            let id = work["workId"].as_str().unwrap_or_default().to_owned();
            let end = ends.get(&id);
            let status = self
                .shells
                .ended
                .get(&id)
                .map(String::as_str)
                .or(end
                    .and_then(|end| end.status)
                    .filter(|status| *status != BackgroundStatus::Running)
                    .map(BackgroundStatus::as_str))
                .or(entry.map(|entry| entry.status.as_str()))
                .unwrap_or("failed");
            work["status"] = json!(summary_status(status));
            work["endedAt"] = json!(now);
            work["cancellable"] = json!(false);
            let tail = end
                .and_then(|end| end.tail.as_deref())
                .or(entry.and_then(|entry| entry.output.as_deref()))
                .and_then(result_summary);
            if let Some(tail) = tail {
                work["resultSummary"] = json!(tail);
            }
            work
        };
        let mut works: Vec<Value> = Vec::new();
        for work in previous {
            let id = work["workId"].as_str().unwrap_or_default();
            if let Some(entry) = running.get(id) {
                // A command that runs again replaces its ended item and keeps its start time.
                works.push(running_work(entry, work["startedAt"].as_u64()));
            } else if work["status"] == "running" {
                works.push(ended_work(work.clone(), terminal.get(id).copied()));
            } else {
                // Already ended: only a later notice can change the status; `endedAt` and the summary stay.
                let mut work = work.clone();
                if let Some(status) = self.shells.ended.get(id) {
                    work["status"] = json!(summary_status(status));
                }
                works.push(work);
            }
        }
        let listed = |id: &str| previous.iter().any(|work| work["workId"] == id);
        for entry in entries.iter().filter(is_shell) {
            if listed(&entry.id) {
                continue;
            }
            let work = running_work(entry, None);
            works.push(if entry.status == BackgroundStatus::Running {
                work
            } else {
                ended_work(work, Some(entry))
            });
        }
        if works == *previous && run_works == self.shells.runs {
            return Vec::new();
        }
        self.shells.works = works;
        self.shells.runs = run_works;
        let mut patch = Map::new();
        patch.insert("backgroundWorks".into(), self.background_works_value());
        vec![json!({"op": "state.updated", "patch": patch})]
    }
}
