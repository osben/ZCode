//! `instructions` attachment（context.md §11.5）：会话开始时的规则文件，之后只宣布差异。
//!
//! 加载结果按会话缓存（[`Memo`]）：规则文件在会话里缓存，压缩后重读。缓存只是
//! 读取缓存；“宣布过什么”的唯一来源是历史里已落库的 `instructions`。

use rust_cli_base::js::string::trim as js_trim;
use rust_cli_base::sync::LockUnpoisoned;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rust_cli_kernel_api::ids::{MessageId, SessionId};
use rust_cli_kernel_api::message::Message;
use rust_cli_prompts::texts::{self, render};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::render::attachments;
use crate::rules::RuleFile;

pub(crate) const SOURCE: &str = "instructions";

/// 重读原因（记录里的 `refreshReason`；本工程只会产生这两种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    SessionStart,
    Compaction,
}

impl Reason {
    fn name(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::Compaction => "compaction",
        }
    }

    fn phrase(self) -> &'static str {
        match self {
            Self::SessionStart => texts::refresh_session_start(),
            Self::Compaction => texts::refresh_compaction(),
        }
    }
}

/// 宣布出去的一个文件（内容去首尾空白）。`kind` 是记录里的 `type`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Announced {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
}

#[derive(Deserialize)]
struct Data {
    files: Vec<Announced>,
    #[serde(default)]
    removed: Vec<String>,
    #[serde(default)]
    changed: bool,
}

/// 当前要宣布的文件：启动时加载的无条件规则。
pub(crate) fn current(files: &[RuleFile]) -> Vec<Announced> {
    current_with(files, false)
}

/// [`current`]. Fork: `js_trim` trims the body as JavaScript `trim()` does, which is what Node announces (U+0085 stays,
/// U+FEFF goes; specs/fork-rust-nested-agents-md.md N5). The Node profile asks for it; the TUI keeps `str::trim`.
pub(crate) fn current_with(files: &[RuleFile], js: bool) -> Vec<Announced> {
    files
        .iter()
        .map(|file| Announced {
            path: file.path.clone(),
            kind: file.kind.name().to_owned(),
            content: if js {
                js_trim(&file.content)
            } else {
                file.content.trim()
            }
            .to_owned(),
        })
        .collect()
}

/// 已宣布的 `path → 文件`：最后一条不带 `changed` 的作为基准，再叠加其后的增量。
/// 顺序同 JS `Map`：覆盖不改位置，删除即移除。没有基准时为 None。
pub(crate) fn announced(history: &[Message]) -> Option<Vec<Announced>> {
    let parsed: Vec<Data> = attachments(history, SOURCE)
        .filter_map(|attachment| serde_json::from_value(attachment.data.clone()).ok())
        .collect();
    let base = parsed.iter().rposition(|data| !data.changed)?;
    let mut map: Vec<Announced> = Vec::new();
    for data in &parsed[base..] {
        for file in &data.files {
            match map.iter_mut().find(|known| known.path == file.path) {
                Some(known) => *known = file.clone(),
                None => map.push(file.clone()),
            }
        }
        map.retain(|known| !data.removed.contains(&known.path));
    }
    Some(map)
}

fn label(kind: &str) -> &'static str {
    match kind {
        "Managed" => texts::instructions_managed(),
        "User" => texts::instructions_user(),
        "Project" => texts::instructions_project(),
        "Local" => texts::instructions_local(),
        "AutoMem" => texts::instructions_automem(),
        _ => "",
    }
}

/// `Contents of <path><label>:\n\n<content>`（`nested_memory` 用空 label、不 trim 的内容）。
pub(crate) fn entry(path: &str, label: &str, content: &str) -> String {
    render(
        texts::instructions_file(),
        &[("path", path), ("label", label), ("content", content)],
    )
}

/// 每个文件一段，空行分隔。内容在 [`current`] 里已经去过首尾空白。
fn entries(files: &[Announced]) -> String {
    files
        .iter()
        .map(|file| entry(&file.path, label(&file.kind), &file.content))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// 一组规则文件按 `instructions` 的格式（说明加每个文件）；没有文件时为 None（`/cd`，tui-manage.md
/// §7.1）。
pub(crate) fn listed(files: &[RuleFile], js_trim: bool) -> Option<String> {
    let current = current_with(files, js_trim);
    (!current.is_empty()).then(|| render(texts::instructions(), &[("files", &entries(&current))]))
}

/// 增量的 `changed` 文字（本工程的增量总带原因）。
fn changed_text(files: &[Announced], removed: &[String], reason: Reason) -> String {
    let listed = entries(files);
    let when = reason.phrase();
    let mut parts = Vec::new();
    if !listed.is_empty() {
        let lead = render(texts::instructions_reread(), &[("when", when)]);
        parts.push(render(
            texts::instructions_changed(),
            &[("lead", &lead), ("files", &listed)],
        ));
    }
    if !removed.is_empty() && listed.is_empty() {
        parts.push(render(texts::instructions_reread_only(), &[("when", when)]));
    }
    parts.extend(
        removed
            .iter()
            .map(|path| render(texts::instructions_removed(), &[("path", path)])),
    );
    parts.join("\n\n")
}

/// Fork (specs/fork-rust-project-memory.md, slice 2): what the project memory profile changes about the announcement.
#[derive(Clone, Copy, Default)]
pub(crate) struct Layout<'a> {
    /// Paths whose read failed: a file that was announced and could not be read now is not announced as removed.
    pub unreadable: &'a [String],
    /// The Host's `memoryIndexAsContext`: the full announcement puts the index in its own block (Node
    /// `renderMemoryAsContextAnnouncement`). Deltas read the same either way.
    pub index_as_context: bool,
    /// Fork: the Node profile trims the announced body as JavaScript `trim()` does.
    pub js_trim: bool,
}

/// The full announcement text of a set of files.
fn full_text(files: &[Announced], index_as_context: bool) -> String {
    if !index_as_context {
        return render(texts::instructions(), &[("files", &entries(files))]);
    }
    let (memory, rest): (Vec<Announced>, Vec<Announced>) = files
        .iter()
        .cloned()
        .partition(|file| file.kind == "AutoMem");
    let mut blocks = Vec::new();
    if !rest.is_empty() {
        let body = render(texts::instructions(), &[("files", &entries(&rest))]);
        blocks.push(format!("{}\n{body}", texts::instructions_agents_md()));
    }
    if !memory.is_empty() {
        blocks.push(render(
            texts::project_memory_context(),
            &[("file", &entries(&memory))],
        ));
    }
    blocks.join("\n\n")
}

/// 这一步的 `instructions`：`(text, data)`，text 未包 `<system-reminder>`。
#[cfg(test)]
pub(crate) fn announce(
    history: &[Message],
    files: &[RuleFile],
    reason: Reason,
) -> Option<(String, Value)> {
    announce_with(history, files, reason, Layout::default())
}

pub(crate) fn announce_with(
    history: &[Message],
    files: &[RuleFile],
    reason: Reason,
    layout: Layout<'_>,
) -> Option<(String, Value)> {
    let current = current_with(files, layout.js_trim);
    let Some(known) = announced(history) else {
        if current.is_empty() {
            return None;
        }
        let text = full_text(&current, layout.index_as_context);
        return Some((text, json!({ "files": current })));
    };
    let files: Vec<Announced> = current
        .iter()
        .filter(|file| {
            !known.iter().any(|old| {
                old.path == file.path && old.content == file.content && old.kind == file.kind
            })
        })
        .cloned()
        .collect();
    let removed: Vec<String> = known
        .iter()
        .filter(|old| !current.iter().any(|file| file.path == old.path))
        .filter(|old| !layout.unreadable.contains(&old.path))
        .map(|old| old.path.clone())
        .collect();
    if files.is_empty() && removed.is_empty() {
        return None;
    }
    let text = changed_text(&files, &removed, reason);
    let mut data = json!({ "files": files });
    if !removed.is_empty() {
        data["removed"] = json!(removed);
    }
    data["changed"] = json!(true);
    data["reason"] = json!(reason.name());
    Some((text, data))
}

#[derive(Clone)]
struct Entry {
    boundary: Option<MessageId>,
    files: Arc<Vec<RuleFile>>,
    reason: Reason,
}

/// 规则文件的读取缓存：每个会话一条，键是会话 ID 加最近一次压缩边界的 ID。
#[derive(Default)]
pub(crate) struct Memo {
    entries: Mutex<HashMap<SessionId, Entry>>,
    /// Fork: the paths the last load of a session could not read (the project memory index).
    unreadable: Mutex<HashMap<SessionId, Vec<String>>>,
}

pub(crate) enum Lookup {
    Hit(Arc<Vec<RuleFile>>, Reason),
    /// 要重读；带上这次重读的原因：同一进程里换了压缩边界为 `compaction`，否则为 `session_start`。
    Miss(Reason),
}

impl Memo {
    pub(crate) fn lookup(&self, session: &SessionId, boundary: Option<&MessageId>) -> Lookup {
        let entries = self.entries.lock_unpoisoned();
        match entries.get(session) {
            Some(entry) if entry.boundary.as_ref() == boundary => {
                Lookup::Hit(entry.files.clone(), entry.reason)
            }
            Some(_) => Lookup::Miss(Reason::Compaction),
            None => Lookup::Miss(Reason::SessionStart),
        }
    }

    pub(crate) fn store(
        &self,
        session: SessionId,
        boundary: Option<MessageId>,
        files: Arc<Vec<RuleFile>>,
        reason: Reason,
    ) {
        let entry = Entry {
            boundary,
            files,
            reason,
        };
        self.entries.lock_unpoisoned().insert(session, entry);
    }

    /// 本会话缓存里的规则文件（不看边界）：压缩时就是被压缩的窗口加载的那一份。
    pub(crate) fn current(&self, session: &SessionId) -> Option<Arc<Vec<RuleFile>>> {
        self.entries
            .lock_unpoisoned()
            .get(session)
            .map(|entry| entry.files.clone())
    }

    /// 会话关闭：丢掉它的缓存（再打开时按 `session_start` 重读，同 `/clear` 与 resume）。
    pub(crate) fn forget(&self, session: &SessionId) {
        self.entries.lock_unpoisoned().remove(session);
        self.unreadable.lock_unpoisoned().remove(session);
    }

    /// Fork: the paths the load of this session could not read.
    pub(crate) fn keep_unreadable(&self, session: &SessionId, paths: Vec<String>) {
        self.unreadable
            .lock_unpoisoned()
            .insert(session.clone(), paths);
    }

    pub(crate) fn unreadable(&self, session: &SessionId) -> Vec<String> {
        self.unreadable
            .lock_unpoisoned()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(test)]
#[path = "instructions_tests.rs"]
mod tests;
