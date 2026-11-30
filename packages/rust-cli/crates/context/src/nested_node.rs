//! Fork: nested AGENTS.md as the Node agent delivers it (specs/fork-rust-nested-agents-md.md). Used only under
//! [`crate::config::InstructionLookup::Node`], the desktop app-server; the TUI and `-p` keep `nested_memory`
//! (`nested.rs`).
//!
//! Node appends one `<system-reminder>` block to the tool result that touched a folder (core
//! `tool/executor/nested-instructions.ts`, `context/nested-instructions/discover.ts`). This module is that discovery:
//! the folders a call touched, the first `AGENTS.md` of each, the history probe, the 16 KiB reader, the budget, and the
//! text. State: none of its own except the stat miss cache; what the model has seen is the history.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use rust_cli_base::js::string::trim as js_trim;
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::env::{EnvError, EnvPath, ReadFile, WorkspaceRef};
use rust_cli_kernel_api::env_files::{FileKind, StatFile};
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::machine::Files;
use rust_cli_kernel_api::message::Message;
use rust_cli_kernel_api::nested_instructions::{
    MAX_CONTEXT_BYTES, NestedCall, NestedReservation, Reserved, result_budget_bytes,
};
use rust_cli_kernel_api::tool_names::{BASH, EDIT, GLOB, GREP, READ, WRITE};
use serde_json::Value;

use crate::nested_node_history::{self as history, History};
use crate::nested_node_paths::Paths;
use crate::nested_node_read::{self as reader, Read};

/// Node `NESTED_INSTRUCTION_MAX_FILE_BYTES`.
pub(crate) const FILE_BYTES: u64 = 16 * 1024;
/// Node `NESTED_INSTRUCTION_MISS_TTL_MS`.
const MISS_TTL_MS: u64 = 30_000;
/// Above this many cached misses an insert sweeps the expired ones.
const MISS_SWEEP: usize = 512;
/// The candidate file name of a folder (Node `DEFAULT_PRIORITY_FILES`).
const CANDIDATE: &str = "AGENTS.md";
/// Node `REMINDER_INTRO`.
const INTRO: &str = "Nested AGENTS.md instructions apply to the folders this tool call touched. Each applies to files under its own folder and is more specific than the workspace instructions. They do not override system, developer or direct user instructions.";
/// Node `FORMATTED_CONTEXT_SEPARATOR` length.
const SEPARATOR_BYTES: usize = 2;

/// Candidate paths that have no `AGENTS.md`, remembered for 30 s per session (Node tracker `misses`).
#[derive(Default)]
pub(crate) struct Misses(Mutex<HashMap<SessionId, HashMap<String, u64>>>);

impl Misses {
    fn known(&self, session: &SessionId, key: &str, now: u64) -> bool {
        let mut sessions = self.0.lock_unpoisoned();
        let Some(misses) = sessions.get_mut(session) else {
            return false;
        };
        match misses.get(key) {
            Some(expires) if now < *expires => true,
            Some(_) => {
                misses.remove(key);
                false
            }
            None => false,
        }
    }

    fn record(&self, session: &SessionId, key: String, now: u64) {
        let mut sessions = self.0.lock_unpoisoned();
        let misses = sessions.entry(session.clone()).or_default();
        if misses.len() >= MISS_SWEEP {
            misses.retain(|_, expires| now < *expires);
        }
        misses.insert(key, now + MISS_TTL_MS);
    }

    /// The session is closed.
    pub(crate) fn forget(&self, session: &SessionId) {
        self.0.lock_unpoisoned().remove(session);
    }
}

/// What discovery reads: the ports and facts of one call.
pub(crate) struct Env<'a> {
    pub files: &'a dyn Files,
    pub workspace: &'a WorkspaceRef,
    pub session: &'a SessionId,
    pub paths: Paths,
    /// The session's shell cwd when the result arrived.
    pub live_cwd: &'a str,
    /// The startup instruction files (the user file and the Project file the model was told).
    pub root_sources: &'a [String],
    pub misses: &'a Misses,
    pub now_ms: u64,
}

/// The tools whose result can carry a nested reminder (Node `resolveNestedInstructionTargets`).
pub(crate) fn triggers(tool: &str) -> bool {
    matches!(tool, READ | EDIT | WRITE | GLOB | GREP | BASH)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Directory,
    /// Glob and Grep `path`: a file or a folder, a stat decides.
    Unknown,
}

struct Targets {
    locations: Vec<(String, Kind)>,
    /// The files the call read or wrote.
    touched: Vec<String>,
}

/// Node `resolveNestedInstructionTargets`. ApplyPatch is not a zcode-rs tool (spec, known difference 1).
fn targets(paths: Paths, tool: &str, input: &Value, cwd: &str) -> Targets {
    let field = |name: &str| {
        input
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !js_trim(value).is_empty())
    };
    let live = |kind| Targets {
        locations: vec![(paths.normalize(cwd), kind)],
        touched: Vec::new(),
    };
    match tool {
        READ | EDIT | WRITE => {
            let files: Vec<String> = field("file_path")
                .map(|value| paths.resolve(value, cwd))
                .into_iter()
                .collect();
            Targets {
                locations: files
                    .iter()
                    .map(|path| (path.clone(), Kind::File))
                    .collect(),
                touched: files,
            }
        }
        GLOB | GREP => match field("path") {
            Some(path) => Targets {
                locations: vec![(paths.resolve(path, cwd), Kind::Unknown)],
                touched: Vec::new(),
            },
            None => live(Kind::Directory),
        },
        BASH => live(Kind::Directory),
        _ => Targets {
            locations: Vec::new(),
            touched: Vec::new(),
        },
    }
}

struct Directory {
    path: String,
    depth: usize,
}

struct Found {
    file: String,
    key: String,
    depth: usize,
    size: u64,
}

struct Selected {
    found: Found,
    read: Read,
}

impl Env<'_> {
    /// Node `discoverNestedInstructions`: the lines of the reminder (the marker lines, the intro, the files), or None when
    /// nothing is delivered.
    pub(crate) async fn reminder(
        &self,
        call: &NestedCall<'_>,
        window: &[&Message],
        reservation: &mut NestedReservation,
    ) -> Option<String> {
        let paths = self.paths;
        let targets = targets(paths, call.tool, call.input, self.live_cwd);
        if targets.locations.is_empty() {
            return None;
        }
        // The room the result leaves for the whole reminder (Node `resolveFormattedContextBudgetBytes`).
        let room = result_budget_bytes(call.tool)
            .saturating_sub(call.text.len())
            .saturating_sub(SEPARATOR_BYTES);
        if room == 0 {
            return None;
        }
        let root = paths.normalize(self.workspace.root.as_str());
        let mut directories = self.directories(&targets, &root).await;
        if directories.is_empty() {
            return None;
        }
        // Deepest first: when the budget runs out the broader folders are the ones dropped.
        directories.sort_by_key(|directory| std::cmp::Reverse(directory.depth));
        let skip: HashSet<String> = self
            .root_sources
            .iter()
            .chain(&targets.touched)
            .map(|path| paths.key(path))
            .collect();
        let mut found = Vec::new();
        for directory in &directories {
            found.extend(self.find(directory, &skip).await);
        }
        if found.is_empty() {
            return None;
        }
        let seen = history::probe(window.iter().copied(), paths, self.live_cwd);
        let mut selected = self
            .select(found, &seen, (room, &root), reservation)
            .await?;
        // The model reads root to leaf.
        selected.sort_by_key(|item| item.found.depth);
        tracing::debug!(
            event = "instructions.nested.discovered",
            delivered = selected.len(),
            "nested instructions discovered"
        );
        Some(wrap(&lines(&selected, paths, &root)))
    }

    /// Every folder from each location up to, not including, the workspace root, once each.
    async fn directories(&self, targets: &Targets, root: &str) -> Vec<Directory> {
        let paths = self.paths;
        let mut starts = Vec::new();
        for (path, kind) in &targets.locations {
            match kind {
                Kind::File => starts.push(paths.dirname(path)),
                Kind::Directory => starts.push(path.clone()),
                Kind::Unknown => {
                    // Containment before the stat: a path outside the workspace gets no file system call.
                    if !paths.strictly_inside(path, root) {
                        continue;
                    }
                    match self.stat(path).await {
                        Ok(Some((FileKind::Directory, _))) => starts.push(path.clone()),
                        Ok(Some((FileKind::File, _))) => starts.push(paths.dirname(path)),
                        Ok(_) => {}
                        Err(error) => {
                            tracing::debug!(event = "instructions.nested.skipped", %error, "nested target stat failed");
                        }
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for start in starts {
            let mut current = paths.normalize(&start);
            while paths.strictly_inside(&current, root) {
                let key = paths.key(&current);
                if seen.insert(key.clone()) {
                    let depth = paths.depth(&key, &paths.key(root));
                    out.push(Directory {
                        path: current.clone(),
                        depth,
                    });
                }
                let parent = paths.dirname(&current);
                if parent == current {
                    break;
                }
                current = parent;
            }
        }
        out
    }

    async fn stat(&self, path: &str) -> Result<Option<(FileKind, u64)>, EnvError> {
        let request = StatFile {
            path: EnvPath::new(path),
        };
        Ok(self
            .files
            .stat(self.workspace, request)
            .await?
            .map(|stat| (stat.kind, stat.size)))
    }

    /// The first existing priority file of a folder decides it. The startup sources and the touched file decide it as
    /// empty.
    async fn find(&self, directory: &Directory, skip: &HashSet<String>) -> Option<Found> {
        let paths = self.paths;
        let file = paths.join(&directory.path, CANDIDATE);
        let key = paths.key(&file);
        if skip.contains(&key) || self.misses.known(self.session, &key, self.now_ms) {
            return None;
        }
        match self.stat(&file).await {
            Ok(Some((FileKind::File, size))) => Some(Found {
                file,
                key,
                depth: directory.depth,
                size,
            }),
            Ok(Some(_)) => None,
            Ok(None) | Err(EnvError::NotFound { .. }) => {
                self.misses.record(self.session, key, self.now_ms);
                None
            }
            Err(error) => {
                tracing::debug!(event = "instructions.nested.skipped", %error, "nested instruction stat failed");
                None
            }
        }
    }

    /// Phase 2 of Node's discovery: dedupe against the history, budget, read, reserve.
    async fn select(
        &self,
        found: Vec<Found>,
        seen: &History,
        (room, root): (usize, &str),
        reservation: &mut NestedReservation,
    ) -> Option<Vec<Selected>> {
        let paths = self.paths;
        let mut selected: Vec<Selected> = Vec::new();
        let mut skipped = 0usize;
        for candidate in found {
            if seen.delivered.contains(&candidate.key) {
                continue;
            }
            // Only an estimate, to avoid reading a file that cannot fit: the reservation below is the check.
            let remaining = signed(MAX_CONTEXT_BYTES)
                - signed(seen.bytes)
                - signed(reservation.pending_bytes(&seen.delivered));
            if signed_u64(candidate.size.min(FILE_BYTES)) > remaining {
                skipped += 1;
                continue;
            }
            let Some(read) = self.read(&candidate).await else {
                continue;
            };
            // The whole reminder with this file has to fit the room the result leaves.
            let mut trial: Vec<&Selected> = selected.iter().collect();
            let item = Selected {
                found: candidate,
                read,
            };
            trial.push(&item);
            if reminder_bytes(&trial, paths, root) > room {
                skipped += 1;
                continue;
            }
            let available = MAX_CONTEXT_BYTES.saturating_sub(seen.bytes);
            match reservation.reserve(
                &item.found.key,
                item.read.bytes_read,
                available,
                &seen.delivered,
            ) {
                Reserved::Duplicate => {}
                Reserved::OverBudget => skipped += 1,
                Reserved::Reserved => selected.push(item),
            }
        }
        if selected.is_empty() {
            if skipped > 0 {
                tracing::debug!(
                    event = "instructions.nested.skipped",
                    skipped,
                    visible_bytes = seen.bytes,
                    "nested instructions skipped by budget"
                );
            }
            return None;
        }
        Some(selected)
    }

    async fn read(&self, candidate: &Found) -> Option<Read> {
        let request = ReadFile {
            path: EnvPath::new(&candidate.file),
        };
        let bytes = match self.files.read_file(self.workspace, request).await {
            Ok(content) => content.bytes,
            Err(error) => {
                tracing::debug!(event = "instructions.nested.skipped", %error, "nested instruction read failed");
                return None;
            }
        };
        let read = reader::read(&bytes, candidate.size);
        if read.is_none() {
            tracing::debug!(
                event = "instructions.nested.skipped",
                "nested instruction has an unsupported or binary encoding"
            );
        }
        read
    }
}

fn signed(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn signed_u64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Node `buildReminderBody`: every marker line first, then the intro, then each file.
fn lines(selected: &[Selected], paths: Paths, root: &str) -> Vec<String> {
    let refs: Vec<&Selected> = selected.iter().collect();
    lines_of(&refs, paths, root)
}

fn lines_of(selected: &[&Selected], paths: Paths, root: &str) -> Vec<String> {
    let mut out: Vec<String> = selected
        .iter()
        .map(|item| history::marker(&item.found.file, item.read.bytes_read))
        .collect();
    out.push(INTRO.to_owned());
    for item in selected {
        out.push(format!(
            "Instructions from: {}",
            paths.display(root, &item.found.file)
        ));
        out.push(item.read.content.trim_end_matches('\n').to_owned());
        if item.read.truncated {
            out.push(format!(
                "[truncated: showing first {} of {} bytes]",
                item.read.bytes_read, item.read.size
            ));
        }
    }
    out
}

fn reminder_bytes(selected: &[&Selected], paths: Paths, root: &str) -> usize {
    wrap(&lines_of(selected, paths, root)).len()
}

/// Node `wrapSystemReminderForSource`: the tags in the text are neutralized, then the block is wrapped.
pub(crate) fn wrap(lines: &[String]) -> String {
    format!(
        "<system-reminder>\n{}\n</system-reminder>",
        escape_tags(&lines.join("\n"))
    )
}

/// Node `escapeNestedSystemReminderTags`: `/<\/?system-reminder\b/gi` has its `<` replaced by `&lt;`.
pub(crate) fn escape_tags(text: &str) -> String {
    const NAME: &str = "system-reminder";
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(offset) = text[at..].find('<') {
        let open = at + offset;
        let mut name = open + 1;
        if bytes.get(name) == Some(&b'/') {
            name += 1;
        }
        let end = name + NAME.len();
        let matches_name = bytes
            .get(name..end)
            .is_some_and(|word| word.eq_ignore_ascii_case(NAME.as_bytes()));
        let boundary = bytes
            .get(end)
            .is_none_or(|next| !(next.is_ascii_alphanumeric() || *next == b'_'));
        if matches_name && boundary {
            out.push_str(&text[copied..open]);
            out.push_str("&lt;");
            copied = open + 1;
        }
        at = open + 1;
    }
    out.push_str(&text[copied..]);
    out
}

#[cfg(test)]
#[path = "nested_node_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "nested_node_golden_tests.rs"]
mod golden_tests;
