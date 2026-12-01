//! 内存里的会话存储。

use rust_cli_base::sync::LockUnpoisoned;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;

use crate::ids::ArtifactId;
use crate::ids::MessageId;
use crate::ids::SessionId;
use crate::message::AttachmentMessage;
use crate::message::Message;
use crate::store::{
    ArtifactPurpose, ArtifactRef, ArtifactStore, CommitReceipt, Fact, FactBatch, ForkReceipt,
    LoadedSession, LocalSettings, SessionFilter, SessionFork, SessionKind, SessionMeta,
    SessionOrder, SessionPage, SessionQuery, SessionRecord, SessionStore, SessionSummary,
    StoreError, StoreQueries,
};

/// 重放事实得到活动历史与 checkpoint 清单：`RevertSet` 之后活动历史 = `kept` + 切点之后追加的
/// 消息（docs/specs/rust-cli/session-lifecycle.md §5.3）；`CheckpointsRestored` 去掉撤销过的。
fn replay(facts: &[Fact]) -> (Vec<Message>, Vec<crate::store::WorkspaceCheckpoint>) {
    let mut all: Vec<Message> = Vec::new();
    let mut active: Vec<usize> = Vec::new();
    let mut checkpoints = Vec::new();
    for fact in facts {
        match fact {
            Fact::MessageAppended { message } => {
                all.push(message.clone());
                active.push(all.len() - 1);
            }
            Fact::RevertSet { cursor } => {
                active = cursor
                    .kept
                    .iter()
                    .filter_map(|id| all.iter().position(|m| m.id() == id))
                    .collect();
            }
            Fact::CheckpointCreated { checkpoint } => checkpoints.push(checkpoint.clone()),
            Fact::CheckpointsRestored { checkpoints: gone } => {
                checkpoints.retain(|c: &crate::store::WorkspaceCheckpoint| !gone.contains(&c.id));
            }
            _ => {}
        }
    }
    (
        active.into_iter().map(|i| all[i].clone()).collect(),
        checkpoints,
    )
}

/// 冷读取按 node-store 的形状切分（工作线 F102，docs/specs/rust-cli/compact.md §5.1）：活动历史（最后一个压缩点起，
/// 保留段接在摘要之后）是模型侧的历史；之前的、不在活动历史里、也不是保留段首尾的消息只供显示。返回（只供显示，模型侧）。
fn split_cold(messages: Vec<Message>) -> (Vec<Message>, Vec<Message>) {
    let Some((start, boundary)) = crate::history::last_boundary(&messages) else {
        return (Vec::new(), messages);
    };
    let mut skip: HashSet<MessageId> = HashSet::new();
    if let Some(segment) = &boundary.preserved {
        skip.extend([segment.head.clone(), segment.tail.clone()]);
    }
    let active: Vec<Message> = crate::history::active(&messages)
        .into_iter()
        .map(std::borrow::Cow::into_owned)
        .collect();
    skip.extend(active.iter().map(|message| message.id().clone()));
    let earlier = messages[..start]
        .iter()
        .filter(|message| !skip.contains(message.id()))
        .cloned()
        .collect();
    (earlier, active)
}

/// 内存里的会话存储：记录每次提交的事实，`load` 重放消息、回退游标与 checkpoint。
#[derive(Default)]
struct MemoryAcpConfig {
    offered: Option<serde_json::Value>,
    choices: std::collections::BTreeMap<String, String>,
    pending: Option<(String, std::collections::BTreeMap<String, String>)>,
}

#[derive(Default)]
pub struct MemoryStore {
    sessions: Mutex<HashMap<SessionId, (SessionMeta, Vec<Fact>)>>,
    sequence: AtomicU64,
    /// 按工作区根记的本机项目规则集（`/permissions`，tui-manage.md §1.1）。
    project_rules: Mutex<HashMap<String, crate::permission::ProjectRules>>,
    /// `activity` 按范围给出的结果（usage.md §5；聚合在 node-store，这里只给前端测试用）。
    activity: Mutex<HashMap<crate::metering::ActivityRange, crate::metering::ActivityStats>>,
    /// 已信任的工作区（workspace-trust.md §2.3）。
    trusted: Mutex<Vec<crate::workspace_trust::TrustKey>>,
    /// 每个批次带的回合锚点，按提交顺序（node-store.md §4，修复线 F6）。
    turns: Mutex<HashMap<SessionId, Vec<Option<crate::store::TurnAnchor>>>>,
    /// 软删除的会话（修复线 F29，node-store.md §5.1）：事实保留，读、列、提交都当作不存在。
    deleted: Mutex<HashSet<SessionId>>,
    /// Fork: the sessions this store holds as drafts ([`Self::mark_draft`]).
    drafts: Mutex<HashSet<SessionId>>,
    /// 测试给的活动时间（`set_updated`）；没有时取创建时间。
    updated: Mutex<HashMap<SessionId, u64>>,
    /// 前端记录（缺口 G2）：按写入顺序，同 key 覆盖。
    records: Mutex<HashMap<SessionId, Vec<crate::store::FrontendRecord>>>,
    /// 冷读取按 node-store 的形状切分压缩过的会话（[`Self::split_at_compaction`]，工作线 F102）。
    split: std::sync::atomic::AtomicBool,
    /// 下一个带 `TitleChanged` 的批次提交失败（[`Self::fail_next_title_change`]）。
    fail_title: std::sync::atomic::AtomicBool,
    /// Fork: the next `session_rules` fails ([`Self::fail_next_session_rules`]).
    fail_rules: std::sync::atomic::AtomicBool,
    /// Fork: the next `set_execution_worktree` fails ([`Self::fail_next_execution_worktree`]).
    fail_execution: std::sync::atomic::AtomicBool,
    /// Fork: the next `records` read fails ([`Self::fail_next_records`]).
    fail_records: std::sync::atomic::AtomicBool,
    /// Fork: the next `reconcile_row` read fails ([`Self::fail_next_reconcile_row`]).
    fail_reconcile: std::sync::atomic::AtomicBool,
    /// Fork: the next `put_record` of this kind fails ([`Self::fail_next_put_record`]).
    fail_put_kind: Mutex<Option<String>>,
    /// Fork: rows a Node agent wrote with a `workspace_id` (a remote identity) besides their directory.
    workspace_keys: Mutex<HashMap<SessionId, String>>,
    /// 下一次 `load` 等这道门（[`Self::hold_next_load`]）。
    load_gate: Mutex<Option<std::sync::Arc<tokio::sync::Notify>>>,
    /// Fork: execution worktrees (node-store `fork_execution_worktree`, set once).
    execution: Mutex<HashMap<SessionId, (crate::env::EnvPath, Option<String>)>>,
    /// Fork: ACP session bindings (`fork_acp_session_binding`).
    acp_bindings: Mutex<HashMap<SessionId, crate::store::AcpSessionBinding>>,
    /// Fork: the ACP config of each session (node-store's `config_options` / `config_choices` columns and
    /// `fork_acp_session_choice`): the display copy, the binding's choices and the pending choices with their agent.
    acp_configs: Mutex<HashMap<SessionId, MemoryAcpConfig>>,
    /// Fork: the next `set_acp_binding` fails ([`Self::fail_next_acp_binding_write`]).
    fail_acp_binding: std::sync::atomic::AtomicBool,
    /// Fork: live `register_runtime` guards per session ([`Self::presence`]).
    presence: std::sync::Arc<Mutex<HashMap<SessionId, usize>>>,
    /// Fork: sessions whose purge started elsewhere ([`Self::start_purge`]).
    purging: Mutex<HashSet<SessionId>>,
    /// Fork: the shared contexts of imported sessions ([`Self::set_shared_context`]).
    shared_contexts: Mutex<HashMap<(SessionId, String), crate::store::SharedContextText>>,
    /// Fork: the entry data of each imported share (`import_shared_context` and the transitions), as node-store's
    /// `v4/shared_context_import` entry holds it.
    shared_entries: Mutex<HashMap<(SessionId, String), serde_json::Map<String, serde_json::Value>>>,
    /// Fork: the session title an import set (the snapshot field shows it).
    shared_titles: Mutex<HashMap<SessionId, String>>,
}

impl MemoryStore {
    /// Fork: holds `session` as a draft the store has not persisted ([`StoreQueries::is_draft`]).
    pub fn mark_draft(&self, session: &SessionId) {
        self.drafts.lock_unpoisoned().insert(session.clone());
    }

    /// Fork: the status of an imported share's entry (`None` when there is none).
    pub fn shared_status(&self, session: &SessionId, context: &str) -> Option<String> {
        self.shared_entries
            .lock_unpoisoned()
            .get(&(session.clone(), context.to_owned()))
            .and_then(|data| data.get("status"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }

    /// Fork: the shared context an imported session holds (the store's `shared_context` answers it).
    pub fn set_shared_context(
        &self,
        session: &SessionId,
        context: &str,
        message: &str,
        text: &str,
    ) {
        self.shared_contexts.lock_unpoisoned().insert(
            (session.clone(), context.to_owned()),
            crate::store::SharedContextText {
                message: MessageId::new(message),
                text: text.to_owned(),
            },
        );
    }

    /// Fork: how many runtime presence guards of `session` are alive (node-store's presence rows).
    pub fn presence(&self, session: &SessionId) -> usize {
        self.presence
            .lock_unpoisoned()
            .get(session)
            .copied()
            .unwrap_or(0)
    }

    /// Fork: a purge of `session` started elsewhere: its presence registration and the request gate answer
    /// `Deleting`, like node-store with a `session_purge` row.
    pub fn start_purge(&self, session: &SessionId) {
        self.purging.lock_unpoisoned().insert(session.clone());
    }

    /// 下一个带 `TitleChanged` 的批次整批提交失败（`Storage` 错误），之后照常（titles.md §4：改名被拒绝时它的记录也不在）。
    pub fn fail_next_title_change(&self) {
        self.fail_title.store(true, Ordering::SeqCst);
    }

    /// Fork: the next `session_rules` read fails (`Storage`), later ones succeed: an open that fails after its load.
    pub fn fail_next_session_rules(&self) {
        self.fail_rules.store(true, Ordering::SeqCst);
    }

    /// Fork: the next `set_execution_worktree` fails (as on a database without the columns), later ones work.
    pub fn fail_next_execution_worktree(&self) {
        self.fail_execution.store(true, Ordering::SeqCst);
    }

    /// Fork: the next `set_acp_binding` fails (a storage error); later writes work.
    pub fn fail_next_acp_binding_write(&self) {
        self.fail_acp_binding.store(true, Ordering::SeqCst);
    }

    /// Fork: the next `put_record` of `kind` fails (a storage error); other kinds and later writes work.
    pub fn fail_next_put_record(&self, kind: &str) {
        *self.fail_put_kind.lock_unpoisoned() = Some(kind.to_owned());
    }

    /// Fork: the session's row carries a Node `workspace_id` (a remote identity) besides its directory.
    pub fn set_workspace_key(&self, session: &SessionId, key: &str) {
        self.workspace_keys
            .lock_unpoisoned()
            .insert(session.clone(), key.to_owned());
    }

    /// Fork: the next `records` read fails (a storage error), later ones work.
    pub fn fail_next_records(&self) {
        self.fail_records.store(true, Ordering::SeqCst);
    }

    /// Fork: the next `reconcile_row` read fails (a storage error), later ones work.
    pub fn fail_next_reconcile_row(&self) {
        self.fail_reconcile.store(true, Ordering::SeqCst);
    }

    /// 下一次 `load` 等到测试放行（`notify_one`）才读，之后的照常：让测试停在“会话正在打开”的窗口里（titles.md §4）。
    pub fn hold_next_load(&self) -> std::sync::Arc<tokio::sync::Notify> {
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        *self.load_gate.lock_unpoisoned() = Some(gate.clone());
        gate
    }

    /// 之后的 `load` 按 node-store 的形状给出压缩过的会话（工作线 F102，compact.md §5.1）：`messages` 从最后一个压缩点开始
    /// （保留段接在摘要之后），之前的放进 `earlier`。缺省不切分（`messages` 是重放出的全部消息）。
    pub fn split_at_compaction(&self) {
        self.split.store(true, Ordering::SeqCst);
    }

    /// Fork: the stored meta of a session (`None` when it was never created).
    pub fn meta(&self, session: &SessionId) -> Option<SessionMeta> {
        self.sessions
            .lock_unpoisoned()
            .get(session)
            .map(|(meta, _)| meta.clone())
    }

    /// 已写下的信任记录（按写入顺序，重复写只留一条）。
    pub fn trusted_keys(&self) -> Vec<crate::workspace_trust::TrustKey> {
        self.trusted.lock_unpoisoned().clone()
    }

    /// 每个成功提交的批次带的回合锚点，按提交顺序。
    pub fn batch_turns(&self, session: &SessionId) -> Vec<Option<crate::store::TurnAnchor>> {
        self.turns
            .lock_unpoisoned()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    pub fn facts(&self, session: &SessionId) -> Vec<Fact> {
        self.sessions
            .lock_unpoisoned()
            .get(session)
            .map(|(_, facts)| facts.clone())
            .unwrap_or_default()
    }

    /// 会话的活动时间（`query_sessions` 的排序与显示，测试用）。
    pub fn set_updated(&self, session: &SessionId, at_ms: u64) {
        self.updated
            .lock_unpoisoned()
            .insert(session.clone(), at_ms);
    }

    /// 已删除的会话（修复线 F29）。
    /// Fork: removes the session row, as `erase_session_tree` hard-deletes it.
    pub fn erase(&self, session: &SessionId) {
        self.sessions.lock_unpoisoned().remove(session);
    }

    pub fn is_deleted(&self, session: &SessionId) -> bool {
        self.deleted.lock_unpoisoned().contains(session)
    }

    /// 会话现在的标题（最后一次写入；node-store 的会话行）。
    pub fn title(&self, session: &SessionId) -> Option<String> {
        let sessions = self.sessions.lock_unpoisoned();
        let (meta, facts) = sessions.get(session)?;
        Some(last_title(facts).unwrap_or_else(|| meta.title.clone()))
    }

    /// 之后 `activity(range)` 返回的结果。
    pub fn set_activity(
        &self,
        range: crate::metering::ActivityRange,
        stats: crate::metering::ActivityStats,
    ) {
        self.activity.lock_unpoisoned().insert(range, stats);
    }
}

#[async_trait]
impl SessionStore for MemoryStore {
    async fn create(&self, meta: SessionMeta) -> Result<(), StoreError> {
        self.sessions
            .lock_unpoisoned()
            .insert(meta.id.clone(), (meta, Vec::new()));
        Ok(())
    }

    async fn commit(
        &self,
        session: &SessionId,
        batch: FactBatch,
    ) -> Result<CommitReceipt, StoreError> {
        if self.is_deleted(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        let titled = batch
            .facts
            .iter()
            .any(|fact| matches!(fact, Fact::TitleChanged { .. }));
        if titled && self.fail_title.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Storage {
                message: "injected title failure".to_owned(),
            });
        }
        let mut sessions = self.sessions.lock_unpoisoned();
        let (meta, facts) = sessions
            .get_mut(session)
            .ok_or_else(|| StoreError::NotFound {
                session: session.clone(),
            })?;
        // “总是允许”与 node-store 一样写进会话所在项目的规则集（追加、去重）。
        for fact in &batch.facts {
            if let Fact::PermissionRulesAdded { behavior, rules } = fact {
                let mut all = self.project_rules.lock_unpoisoned();
                let project = all
                    .entry(meta.workspace.root.as_str().to_owned())
                    .or_default();
                let list = match behavior {
                    crate::permission::RuleBehavior::Allow => &mut project.allow,
                    crate::permission::RuleBehavior::Deny => &mut project.deny,
                    crate::permission::RuleBehavior::Ask => &mut project.ask,
                };
                for rule in rules {
                    if !list.contains(rule) {
                        list.push(rule.clone());
                    }
                }
            }
        }
        facts.extend(batch.facts);
        self.turns
            .lock_unpoisoned()
            .entry(session.clone())
            .or_default()
            .push(batch.turn);
        Ok(CommitReceipt {
            sequence: self.sequence.fetch_add(1, Ordering::Relaxed) + 1,
        })
    }

    async fn load(&self, session: &SessionId) -> Result<LoadedSession, StoreError> {
        let gate = self.load_gate.lock_unpoisoned().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if self.is_deleted(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        let sessions = self.sessions.lock_unpoisoned();
        let (meta, facts) = sessions.get(session).ok_or_else(|| StoreError::NotFound {
            session: session.clone(),
        })?;
        let (messages, checkpoints) = replay(facts);
        // 标题与 node-store 的会话行一样取最后一次写入（会话关闭后再打开时 actor 从这里拿标题）。
        let title = last_title(facts);
        let title_pending = title.is_none();
        let goal_target = facts.iter().rev().find_map(|fact| match fact {
            Fact::GoalTargetSaved { goal, .. } => Some(Some(goal.clone())),
            Fact::GoalTargetCleared => Some(None),
            _ => None,
        });
        let goal_verifications =
            crate::goal::latest_steps(facts.iter().filter_map(|fact| match fact {
                Fact::GoalVerificationRecorded {
                    verification,
                    at_ms,
                } => Some(crate::goal::RecordedVerification {
                    verification: verification.clone(),
                    at_ms: *at_ms,
                }),
                _ => None,
            }));
        let mut meta = meta.clone();
        if let Some(title) = title {
            meta.title = title;
        }
        let execution_worktree = match self.execution.lock_unpoisoned().get(session) {
            Some((path, branch)) => {
                let workspace = std::mem::replace(&mut meta.workspace.root, path.clone());
                Some(crate::session_ops::ExecutionWorktreeFact {
                    path: path.clone(),
                    workspace,
                    branch: branch.clone(),
                    missing: false,
                })
            }
            None => None,
        };
        let (earlier, messages) = if self.split.load(Ordering::SeqCst) {
            split_cold(messages)
        } else {
            (Vec::new(), messages)
        };
        Ok(LoadedSession {
            commands: Default::default(),
            meta,
            messages,
            earlier,
            preserved_usage: Vec::new(),
            // 最后一次模型选择，像 node-store 的 `state::selection`（会话的恢复只认库里存的，测试替身以前永远给
            // `None`，靠运行时的缺省补，掩盖了“没有选择的历史会话不得拿缺省当自己的选择”）。
            model: facts.iter().rev().find_map(|fact| match fact {
                Fact::ModelSelected { selection } => Some(selection.clone()),
                _ => None,
            }),
            // 执行状态也照库推导（node-store `state::execution`：最后一条 `runtime/execution_state` 整体覆盖，
            // 否则退回 `ModeChanged`）；以前写死 None/false，会掩盖执行状态恢复的回归。
            mode: facts.iter().rev().find_map(|fact| match fact {
                Fact::ExecutionChanged { state } => Some(state.mode),
                Fact::ModeChanged { mode } => Some(*mode),
                _ => None,
            }),
            plan: facts
                .iter()
                .rev()
                .find_map(|fact| match fact {
                    Fact::ExecutionChanged { state } => Some(state.plan),
                    _ => None,
                })
                .unwrap_or(false),
            checkpoints,
            // 最后一个批次之后的当前轮（node-store 按库推导；这里取最后一个带锚点的批次）。
            turn: self
                .turns
                .lock_unpoisoned()
                .get(session)
                .and_then(|turns| turns.iter().rev().find_map(Clone::clone)),
            last_turn_failed: last_turn_failed(facts),
            title_pending,
            title_source: None,
            // Fork (B3): the last committed grant receipt, as node-store reads it back.
            permission_grant: facts.iter().rev().find_map(|fact| match fact {
                Fact::PermissionGranted { interaction, .. } => Some(interaction.clone()),
                _ => None,
            }),
            goal_target: goal_target.flatten(),
            goal_verifications,
            message_models: Default::default(),
            // Fork (9.62): the committed result displays, as node-store reads them back from the parts.
            tool_displays: facts
                .iter()
                .filter_map(|fact| match fact {
                    Fact::ToolDisplayed { tool_use, display } => {
                        Some((tool_use.clone(), display.clone()))
                    }
                    _ => None,
                })
                .collect(),
            // Fork: the committed marks, folded in order as node-store reads them back from the metadata.
            marks: facts
                .iter()
                .fold(std::collections::BTreeMap::new(), |mut marks, fact| {
                    if let Fact::MessageMarked { message, mark } = fact {
                        let next = marks.get(message).copied().unwrap_or_default().with(*mark);
                        marks.insert(message.clone(), next);
                    }
                    marks
                }),
            execution_worktree,
        })
    }

    async fn list(&self, _filter: SessionFilter) -> Result<Vec<SessionSummary>, StoreError> {
        let deleted = self.deleted.lock_unpoisoned().clone();
        Ok(self
            .sessions
            .lock_unpoisoned()
            .values()
            .filter(|(meta, _)| !deleted.contains(&meta.id))
            .map(|(meta, _)| SessionSummary {
                id: meta.id.clone(),
                title: meta.title.clone(),
                updated_at_ms: meta.created_at_ms,
                created_at_ms: meta.created_at_ms,
                last_outcome: None,
                parent: meta.parent.clone(),
                title_source: None,
                incognito: meta.incognito.is_some(),
            })
            .collect())
    }

    async fn shared_context(
        &self,
        session: &SessionId,
        context_id: &str,
    ) -> Result<Option<crate::store::SharedContextText>, StoreError> {
        Ok(self
            .shared_contexts
            .lock_unpoisoned()
            .get(&(session.clone(), context_id.to_owned()))
            .cloned())
    }

    /// `Fact::Entry` 按写入顺序（node-store 的同一口径，cross-session.md §2.2）。
    async fn entries(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<(String, serde_json::Value)>, StoreError> {
        let sessions = self.sessions.lock_unpoisoned();
        let (_, facts) = sessions.get(session).ok_or_else(|| StoreError::NotFound {
            session: session.clone(),
        })?;
        Ok(facts
            .iter()
            .filter_map(|fact| match fact {
                Fact::Entry {
                    kind: entry,
                    id,
                    data,
                } if entry == kind => Some((id.clone(), data.clone())),
                _ => None,
            })
            .collect())
    }

    /// Node `/fork` 的替身：活动历史到 `through` 为止原样复制（内存里不必换 ID），末尾是一条
    /// `source = fork` 的 attachment（正文是简化的分叉提示）。
    async fn fork(&self, fork: SessionFork) -> Result<ForkReceipt, StoreError> {
        let mut sessions = self.sessions.lock_unpoisoned();
        // B1.3 (ocr): node-store's fork lands in `insert into session`, and the id primary key fails
        // the whole transaction — no child row. The double refuses a taken child id the same way,
        // instead of upserting over it.
        if sessions.contains_key(&fork.child) {
            return Err(StoreError::Unsupported {
                what: format!("session id already exists: {}", fork.child),
            });
        }
        let (parent, facts) =
            sessions
                .get(&fork.parent)
                .cloned()
                .ok_or_else(|| StoreError::NotFound {
                    session: fork.parent.clone(),
                })?;
        let (messages, _) = replay(&facts);
        let side_chat = fork.kind == crate::store::ForkKind::SelectionSideChat;
        let end = match &fork.through {
            Some(through) => {
                messages
                    .iter()
                    .position(|m| m.id() == through)
                    .ok_or_else(|| StoreError::Storage {
                        message: format!(
                            "Checkpoint message not found in session store: {through}"
                        ),
                    })?
                    + 1
            }
            None if side_chat => 0,
            None => {
                return Err(StoreError::Storage {
                    message: "a fork needs a message to copy through".to_owned(),
                });
            }
        };
        let title = if parent.title.is_empty() {
            crate::title::UNTITLED
        } else {
            parent.title.as_str()
        };
        let meta = SessionMeta {
            id: fork.child.clone(),
            kind: SessionKind::Fork,
            parent: Some(parent.id.clone()),
            workspace: parent.workspace.clone(),
            title: if side_chat {
                "Selection side chat".to_owned()
            } else {
                format!("Fork of {title}")
            },
            trace: parent.trace.clone(),
            created_at_ms: fork.created_at_ms,
            incognito: parent.incognito,
        };
        let notice = if side_chat {
            Message::Attachment(AttachmentMessage {
                id: MessageId::new(format!("msg_side_chat_boundary_{}", fork.child)),
                source: crate::store::SELECTION_SIDE_CHAT_SOURCE.to_owned(),
                text: rust_cli_base::reminder::wrap(crate::store::SELECTION_SIDE_CHAT_BOUNDARY),
                data: serde_json::Value::Null,
            })
        } else {
            Message::Attachment(AttachmentMessage {
                id: MessageId::new(format!("msg_fork_notice_{}", fork.child)),
                source: "fork".to_owned(),
                text: rust_cli_base::reminder::wrap(&format!(
                    "This session was forked from {}.",
                    parent.id
                )),
                data: serde_json::Value::Null,
            })
        };
        let mut copied = vec![
            Fact::ModelSelected {
                selection: fork.selection,
            },
            Fact::ExecutionChanged {
                state: crate::permission::ExecutionState::from_parts(fork.mode, fork.plan),
            },
        ];
        copied.extend(
            messages[..end]
                .iter()
                .chain(std::iter::once(&notice))
                .map(|message| Fact::MessageAppended {
                    message: message.clone(),
                }),
        );
        // B1.3: the child's execution worktree, as node-store's fork transaction writes it (no branch: the
        // Host created the worktree). The knob fails the write before the row, like node-store's
        // missing-columns transaction failure (no child row).
        if let Some(root) = fork.execution {
            let mut execution = self.execution.lock_unpoisoned();
            if execution
                .get(&fork.child)
                .is_some_and(|(existing, _)| existing.as_str() != root.as_str())
                || self
                    .fail_execution
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(StoreError::Unsupported {
                    what: "execution worktree columns unavailable".to_owned(),
                });
            }
            execution.insert(fork.child.clone(), (root, None));
        }
        sessions.insert(fork.child, (meta, copied));
        Ok(ForkReceipt { copied: end })
    }

    /// node-store 的同一口径（node-store.md §5.1）：按根目录筛、删除的不列、按时间从新到旧（同一时刻 id 大的在前）。
    async fn query_sessions(&self, query: SessionQuery) -> Result<SessionPage, StoreError> {
        let deleted = self.deleted.lock_unpoisoned().clone();
        let updated = self.updated.lock_unpoisoned().clone();
        let mut records: Vec<SessionRecord> = self
            .sessions
            .lock_unpoisoned()
            .values()
            .filter(|(meta, _)| !deleted.contains(&meta.id) && meta.kind != SessionKind::Subagent)
            .filter(|(meta, _)| {
                query
                    .root
                    .as_ref()
                    .is_none_or(|root| &meta.workspace.root == root)
            })
            .map(|(meta, facts)| SessionRecord {
                id: meta.id.clone(),
                title: last_title(facts).unwrap_or_else(|| meta.title.clone()),
                root: meta.workspace.root.clone(),
                created_at_ms: meta.created_at_ms,
                updated_at_ms: updated.get(&meta.id).copied().unwrap_or(meta.created_at_ms),
                first_prompt: first_prompt(facts),
            })
            .collect();
        records.sort_by(|a, b| {
            let key = |r: &SessionRecord| match query.order {
                SessionOrder::Updated => r.updated_at_ms,
                SessionOrder::Created => r.created_at_ms,
            };
            key(b)
                .cmp(&key(a))
                .then_with(|| b.id.as_str().cmp(a.id.as_str()))
        });
        let more = query.limit > 0 && records.len() > query.limit;
        if query.limit > 0 {
            records.truncate(query.limit);
        }
        Ok(SessionPage {
            sessions: records,
            more,
        })
    }

    async fn rename(&self, session: &SessionId, title: &str) -> Result<(), StoreError> {
        if self.is_deleted(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        let mut sessions = self.sessions.lock_unpoisoned();
        let (_, facts) = sessions
            .get_mut(session)
            .ok_or_else(|| StoreError::NotFound {
                session: session.clone(),
            })?;
        facts.push(Fact::TitleChanged {
            title: title.to_owned(),
        });
        Ok(())
    }

    async fn delete(&self, session: &SessionId) -> Result<(), StoreError> {
        if !self.sessions.lock_unpoisoned().contains_key(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        self.deleted.lock_unpoisoned().insert(session.clone());
        Ok(())
    }
}

#[async_trait]
impl LocalSettings for MemoryStore {
    async fn project_rules(
        &self,
        workspace: &crate::env::WorkspaceRef,
    ) -> Result<crate::permission::ProjectRules, StoreError> {
        Ok(self
            .project_rules
            .lock_unpoisoned()
            .get(workspace.root.as_str())
            .cloned()
            .unwrap_or_default())
    }

    /// 与 node-store 相同的语义：这一类里先删、再加并去重（保留先出现的）。
    async fn change_project_rules(
        &self,
        workspace: &crate::env::WorkspaceRef,
        change: crate::store::ProjectRulesChange,
    ) -> Result<crate::permission::ProjectRules, StoreError> {
        use crate::permission::RuleBehavior;
        let mut all = self.project_rules.lock_unpoisoned();
        let rules = all.entry(workspace.root.as_str().to_owned()).or_default();
        let list = match change.behavior {
            RuleBehavior::Allow => &mut rules.allow,
            RuleBehavior::Deny => &mut rules.deny,
            RuleBehavior::Ask => &mut rules.ask,
        };
        list.retain(|rule| !change.remove.contains(rule));
        for rule in change.add {
            if !list.contains(&rule) {
                list.push(rule);
            }
        }
        Ok(rules.clone())
    }

    async fn trusted_workspace(
        &self,
        candidates: &[crate::workspace_trust::TrustKey],
    ) -> Result<Option<crate::workspace_trust::TrustKey>, StoreError> {
        let trusted = self.trusted.lock_unpoisoned();
        Ok(candidates.iter().find(|key| trusted.contains(key)).cloned())
    }

    async fn trust_workspace(
        &self,
        key: &crate::workspace_trust::TrustKey,
    ) -> Result<(), StoreError> {
        let mut trusted = self.trusted.lock_unpoisoned();
        if !trusted.contains(key) {
            trusted.push(key.clone());
        }
        Ok(())
    }

    /// 群协作会话自己的规则集：内存里没有这种会话（node-store 读会话行的 `permission.scope`）。
    async fn session_rules(
        &self,
        _session: &SessionId,
    ) -> Result<Option<crate::permission::ProjectRules>, StoreError> {
        if self.fail_rules.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Storage {
                message: "injected session rules failure".to_owned(),
            });
        }
        Ok(None)
    }

    /// 本机项目的持久模式：内存里不记（node-store 读 `local_setting`），总是没有。
    async fn project_mode(
        &self,
        _workspace: &crate::env::WorkspaceRef,
    ) -> Result<Option<crate::permission::PermissionMode>, StoreError> {
        Ok(None)
    }
}

#[async_trait]
impl StoreQueries for MemoryStore {
    async fn is_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        Ok(self.drafts.lock_unpoisoned().contains(session))
    }

    async fn import_shared_context(
        &self,
        session: &SessionId,
        import: &crate::store::SharedContextImport,
    ) -> Result<(), StoreError> {
        let context = import
            .provenance
            .get("contextId")
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| format!("legacy-shared-context-{session}"), str::to_owned);
        let mut data = import.provenance.clone();
        data.insert("contextId".to_owned(), context.clone().into());
        data.entry("status").or_insert_with(|| "pending".into());
        self.set_shared_context(
            session,
            &context,
            &format!("msg_{session}_shared_context"),
            &import.markdown,
        );
        self.shared_titles
            .lock_unpoisoned()
            .insert(session.clone(), import.title.clone());
        self.shared_entries
            .lock_unpoisoned()
            .insert((session.clone(), context), data);
        Ok(())
    }

    async fn shared_context_state(
        &self,
        session: &SessionId,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let Some(title) = self.shared_titles.lock_unpoisoned().get(session).cloned() else {
            return Ok(None);
        };
        let entries = self.shared_entries.lock_unpoisoned();
        let data = entries
            .iter()
            .find(|((owner, _), _)| owner == session)
            .map(|(_, data)| data);
        let text = |key: &str| {
            data.and_then(|data| data.get(key))
                .and_then(serde_json::Value::as_str)
        };
        Ok(Some(
            match (text("contextId"), text("shareUrl"), text("status")) {
                (Some(context), Some(url), Some(status)) => {
                    serde_json::json!({"contextId": context, "title": title, "shareUrl": url, "status": status})
                }
                _ => serde_json::json!({"title": title}),
            },
        ))
    }

    async fn transition_shared_context(
        &self,
        session: &SessionId,
        transition: &crate::store::SharedContextTransition,
    ) -> Result<bool, StoreError> {
        let mut entries = self.shared_entries.lock_unpoisoned();
        let Some(data) = entries.get_mut(&(session.clone(), transition.context_id.clone())) else {
            return Ok(false);
        };
        let current = data.get("status").and_then(serde_json::Value::as_str);
        if !transition
            .expected
            .iter()
            .any(|status| Some(status.as_str()) == current)
        {
            return Ok(false);
        }
        data.insert("status".to_owned(), transition.status.clone().into());
        if let Some(source) = &transition.source_id {
            data.insert("sourceId".to_owned(), source.clone().into());
        }
        Ok(true)
    }

    async fn register_runtime(
        &self,
        session: &SessionId,
    ) -> Result<crate::store::RuntimePresence, StoreError> {
        // One step under the `purging` lock, as the insert guard is node-store's barrier: a purge started elsewhere
        // either refuses this registration or sees its presence.
        let purging = self.purging.lock_unpoisoned();
        if purging.contains(session) {
            return Err(StoreError::Deleting);
        }
        *self
            .presence
            .lock_unpoisoned()
            .entry(session.clone())
            .or_default() += 1;
        drop(purging);
        let (presence, session) = (self.presence.clone(), session.clone());
        Ok(crate::store::RuntimePresence::new(move || {
            let mut presence = presence.lock_unpoisoned();
            if let Some(count) = presence.get_mut(&session) {
                *count -= 1;
                if *count == 0 {
                    presence.remove(&session);
                }
            }
        }))
    }

    async fn assert_not_deleting(&self, sessions: &[SessionId]) -> Result<(), StoreError> {
        let purging = self.purging.lock_unpoisoned();
        if sessions.iter().any(|session| purging.contains(session)) {
            return Err(StoreError::Deleting);
        }
        Ok(())
    }

    /// 会话与以它为祖先的会话里 `ModelCalled{status: completed}` 的耗时之和（node-store 的同一口径，usage.md §4）。
    async fn metering(
        &self,
        session: &SessionId,
    ) -> Result<crate::metering::SessionMetering, StoreError> {
        let sessions = self.sessions.lock_unpoisoned();
        if !sessions.contains_key(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        let descends = |start: &SessionId| {
            let mut id = start.clone();
            loop {
                if &id == session {
                    return true;
                }
                match sessions.get(&id).and_then(|(meta, _)| meta.parent.clone()) {
                    Some(parent) => id = parent,
                    None => return false,
                }
            }
        };
        let api_duration_ms = sessions
            .iter()
            .filter(|(id, _)| descends(id))
            .flat_map(|(_, (_, facts))| facts)
            .filter_map(|fact| match fact {
                Fact::ModelCalled { call }
                    if call.status == crate::metering::CallStatus::Completed =>
                {
                    Some(call.completed_at_ms.saturating_sub(call.started_at_ms))
                }
                _ => None,
            })
            .sum();
        Ok(crate::metering::SessionMetering { api_duration_ms })
    }

    /// 会话里 `ModelCalled{source: 主线程或子代理, status: completed}` 的聚合（node-store 的同一口径，usage.md §4.1；
    /// 子代理的请求只在子会话里，F112）：用量缺失时输入与缓存读都算未知；“最近一个”是最后提交的那个。
    async fn request_stats(
        &self,
        session: &SessionId,
    ) -> Result<crate::metering::RequestStats, StoreError> {
        let sessions = self.sessions.lock_unpoisoned();
        let (_, facts) = sessions.get(session).ok_or_else(|| StoreError::NotFound {
            session: session.clone(),
        })?;
        let mut stats = crate::metering::RequestStats::default();
        for fact in facts {
            let Fact::ModelCalled { call } = fact else {
                continue;
            };
            let own_loop = matches!(
                call.source,
                crate::model::QuerySource::MainThread | crate::model::QuerySource::Subagent(_)
            );
            if !own_loop || call.status != crate::metering::CallStatus::Completed {
                continue;
            }
            stats.requests += 1;
            match &call.usage {
                // Node 归一化的输入含缓存读写（usage.md §2.2）。
                Some(usage) => {
                    stats.input_tokens += usage.input_tokens
                        + usage.cache_creation_input_tokens
                        + usage.cache_read_input_tokens;
                    stats.cache_read_tokens += usage.cache_read_input_tokens;
                }
                None => stats.unknown_cache_usage = true,
            }
            let output = call.usage.map(|usage| usage.output_tokens);
            stats.output_tokens += output.unwrap_or(0);
            let generation = call.first_token_at_ms.and_then(|first| {
                let ms = call.completed_at_ms.saturating_sub(first);
                (ms > 0).then_some(ms)
            });
            if let (Some(output), Some(ms)) = (output.filter(|o| *o > 0), generation) {
                stats.measured_output_tokens += output;
                stats.generation_ms += ms;
            }
            stats.last = Some(crate::metering::LastRequest {
                output_tokens: output,
                duration_ms: Some(call.completed_at_ms.saturating_sub(call.started_at_ms)),
                first_token_ms: call
                    .first_token_at_ms
                    .map(|first| first.saturating_sub(call.started_at_ms)),
            });
        }
        Ok(stats)
    }

    async fn activity(
        &self,
        query: crate::metering::ActivityQuery,
    ) -> Result<crate::metering::ActivityStats, StoreError> {
        Ok(self
            .activity
            .lock_unpoisoned()
            .get(&query.range)
            .cloned()
            .unwrap_or_else(|| crate::metering::ActivityStats {
                range: Some(query.range),
                today: query.today,
                ..Default::default()
            }))
    }

    /// 前端记录（缺口 G2）：会话要存在；同 key 覆盖原位置。
    async fn put_record(
        &self,
        session: &SessionId,
        record: &crate::store::FrontendRecord,
    ) -> Result<(), StoreError> {
        if !self.sessions.lock_unpoisoned().contains_key(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        {
            let mut failing = self.fail_put_kind.lock_unpoisoned();
            if failing.as_deref() == Some(record.kind.as_str()) {
                *failing = None;
                return Err(StoreError::Unsupported {
                    what: "frontend records".to_owned(),
                });
            }
        }
        let mut records = self.records.lock_unpoisoned();
        let list = records.entry(session.clone()).or_default();
        match list.iter_mut().find(|known| known.key == record.key) {
            Some(known) => *known = record.clone(),
            None => list.push(record.clone()),
        }
        Ok(())
    }

    async fn records(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<crate::store::FrontendRecord>, StoreError> {
        if self.fail_records.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Unsupported {
                what: "frontend records".to_owned(),
            });
        }
        Ok(self
            .records
            .lock_unpoisoned()
            .get(session)
            .map(|list| {
                list.iter()
                    .filter(|record| record.kind == kind)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Fork: the reconcile row, in node-store's shape (`reconcile_row::row`): the session row's listing fields.
    /// A missing row is `None`; the next read can be made to fail ([`Self::fail_next_reconcile_row`]).
    async fn reconcile_row(
        &self,
        session: &SessionId,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        if self.fail_reconcile.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Storage {
                message: "database or disk is full".to_owned(),
            });
        }
        let sessions = self.sessions.lock_unpoisoned();
        let Some((meta, _)) = sessions.get(session) else {
            return Ok(None);
        };
        let identity = self.workspace_keys.lock_unpoisoned().get(session).cloned();
        // The memory store keeps only the fact, not the time; the readers check null versus non-null.
        let deleted = self
            .deleted
            .lock_unpoisoned()
            .contains(session)
            .then_some(1);
        let time_updated = self
            .updated
            .lock_unpoisoned()
            .get(session)
            .copied()
            .unwrap_or(meta.created_at_ms);
        Ok(Some(serde_json::json!({
            "directory": meta.workspace.root.as_str(),
            "workspaceId": identity,
            "title": meta.title,
            "titleSource": serde_json::Value::Null,
            "timeCreated": meta.created_at_ms,
            "timeUpdated": time_updated,
            "timeTitleUpdated": serde_json::Value::Null,
            "timeDeleted": deleted,
            "lastOutcome": serde_json::Value::Null,
        })))
    }

    /// Fork: `session/subagents` rows for the protocol tests: the parent lookup answers Node's
    /// session-unavailable error; parts/children stay empty (tests seed the projection directly).
    async fn subagent_rows(&self, session: &SessionId) -> Result<serde_json::Value, StoreError> {
        let sessions = self.sessions.lock_unpoisoned();
        let Some((meta, _)) = sessions.get(session) else {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        };
        let time_updated = self
            .updated
            .lock_unpoisoned()
            .get(session)
            .copied()
            .unwrap_or(meta.created_at_ms);
        Ok(serde_json::json!({
            "parent": {"id": session.as_str(), "timeUpdated": time_updated},
            "parts": [],
        }))
    }

    /// Fork: the subagent sessions whose parent chain reaches `root` through subagent sessions only.
    async fn subagent_child_ids(&self, root: &SessionId) -> Result<Vec<SessionId>, StoreError> {
        let sessions = self.sessions.lock_unpoisoned();
        let mut found: Vec<SessionId> = Vec::new();
        let mut frontier = vec![root.clone()];
        while let Some(parent) = frontier.pop() {
            let mut children: Vec<SessionId> = sessions
                .values()
                .filter(|(meta, _)| {
                    meta.kind == crate::store::SessionKind::Subagent
                        && meta.parent.as_ref() == Some(&parent)
                })
                .map(|(meta, _)| meta.id.clone())
                .collect();
            children.sort();
            frontier.extend(children.iter().cloned());
            found.extend(children);
        }
        Ok(found)
    }

    /// Fork: the memory store persists no child rows.
    async fn subagent_children(&self, _ids: Vec<String>) -> Result<serde_json::Value, StoreError> {
        Ok(serde_json::json!({"children": []}))
    }

    async fn execution_worktree(
        &self,
        session: &SessionId,
    ) -> Result<Option<crate::store::ExecutionWorktree>, StoreError> {
        let directory = match self.sessions.lock_unpoisoned().get(session) {
            Some((meta, _)) => meta.workspace.root.clone(),
            None => return Ok(None),
        };
        Ok(self
            .execution
            .lock_unpoisoned()
            .get(session)
            .map(|(path, branch)| crate::store::ExecutionWorktree {
                directory,
                path: path.clone(),
                branch: branch.clone(),
            }))
    }

    async fn session_workspace_key(
        &self,
        session: &SessionId,
    ) -> Result<Option<String>, StoreError> {
        let stored = self.workspace_keys.lock_unpoisoned().get(session).cloned();
        Ok(self
            .sessions
            .lock_unpoisoned()
            .get(session)
            .map(|(meta, _)| stored.unwrap_or_else(|| meta.workspace.root.as_str().to_owned())))
    }

    async fn session_workspace(
        &self,
        session: &SessionId,
    ) -> Result<Option<crate::store::SessionWorkspace>, StoreError> {
        let identity = self.workspace_keys.lock_unpoisoned().get(session).cloned();
        Ok(self
            .sessions
            .lock_unpoisoned()
            .get(session)
            .map(|(meta, _)| crate::store::SessionWorkspace {
                directory: meta.workspace.root.as_str().to_owned(),
                identity,
            }))
    }

    async fn set_execution_worktree(
        &self,
        session: &SessionId,
        path: &crate::env::EnvPath,
        branch: Option<&str>,
    ) -> Result<(), StoreError> {
        if !self.sessions.lock_unpoisoned().contains_key(session) {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        }
        if self.fail_execution.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Unsupported {
                what: "execution worktree columns".to_owned(),
            });
        }
        self.execution
            .lock_unpoisoned()
            .entry(session.clone())
            .or_insert_with(|| (path.clone(), branch.map(str::to_owned)));
        Ok(())
    }

    async fn acp_binding(
        &self,
        session: &SessionId,
    ) -> Result<Option<crate::store::AcpSessionBinding>, StoreError> {
        Ok(self.acp_bindings.lock_unpoisoned().get(session).cloned())
    }

    async fn set_acp_binding(
        &self,
        session: &SessionId,
        binding: &crate::store::AcpSessionBinding,
    ) -> Result<(), StoreError> {
        if self.fail_acp_binding.swap(false, Ordering::SeqCst) {
            return Err(StoreError::Storage {
                message: "ACP binding write failed".to_owned(),
            });
        }
        self.acp_bindings
            .lock_unpoisoned()
            .insert(session.clone(), binding.clone());
        // node-store `set_binding`: pending choices of the same agent move into the binding's choices.
        let mut configs = self.acp_configs.lock_unpoisoned();
        let config = configs.entry(session.clone()).or_default();
        if let Some((agent, pending)) = config.pending.take()
            && agent == binding.agent_id
        {
            config.choices.extend(pending);
        }
        Ok(())
    }

    /// node-store `config`: the binding's state, else the pending choices with their agent.
    async fn acp_config(
        &self,
        session: &SessionId,
    ) -> Result<crate::store::AcpSessionConfig, StoreError> {
        let bound = self
            .acp_bindings
            .lock_unpoisoned()
            .get(session)
            .map(|binding| binding.agent_id.clone());
        let configs = self.acp_configs.lock_unpoisoned();
        let config = configs.get(session);
        Ok(match (bound, config) {
            (Some(agent), config) => crate::store::AcpSessionConfig {
                agent_id: Some(agent),
                offered: config.and_then(|config| config.offered.clone()),
                choices: config
                    .map(|config| config.choices.clone())
                    .unwrap_or_default(),
            },
            (
                None,
                Some(MemoryAcpConfig {
                    pending: Some((agent, choices)),
                    ..
                }),
            ) => crate::store::AcpSessionConfig {
                agent_id: Some(agent.clone()),
                offered: None,
                choices: choices.clone(),
            },
            (None, _) => crate::store::AcpSessionConfig::default(),
        })
    }

    async fn clear_acp_binding(&self, session: &SessionId) -> Result<(), StoreError> {
        self.acp_bindings.lock_unpoisoned().remove(session);
        self.acp_configs.lock_unpoisoned().remove(session);
        Ok(())
    }

    /// node-store `set_offered`: only a binding keeps a display copy.
    async fn set_acp_offered(
        &self,
        session: &SessionId,
        offered: &serde_json::Value,
    ) -> Result<(), StoreError> {
        if self.acp_bindings.lock_unpoisoned().contains_key(session) {
            self.acp_configs
                .lock_unpoisoned()
                .entry(session.clone())
                .or_default()
                .offered = Some(offered.clone());
        }
        Ok(())
    }

    /// node-store `set_choice`: the binding's choices, or the pending choices (replaced for another agent).
    async fn set_acp_choice(
        &self,
        session: &SessionId,
        agent_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<(), StoreError> {
        let bound = self
            .acp_bindings
            .lock_unpoisoned()
            .get(session)
            .map(|binding| binding.agent_id.clone());
        let mut configs = self.acp_configs.lock_unpoisoned();
        let config = configs.entry(session.clone()).or_default();
        match bound {
            Some(agent) if agent != agent_id => {
                return Err(StoreError::Storage {
                    message: "the session is bound to another ACP agent".to_owned(),
                });
            }
            Some(_) => {
                config
                    .choices
                    .insert(config_id.to_owned(), value.to_owned());
            }
            None => {
                let pending = match config.pending.take() {
                    Some((agent, choices)) if agent == agent_id => choices,
                    _ => std::collections::BTreeMap::new(),
                };
                let mut pending = pending;
                pending.insert(config_id.to_owned(), value.to_owned());
                config.pending = Some((agent_id.to_owned(), pending));
            }
        }
        Ok(())
    }

    /// Fork: the reserved row's profile, set once (the meta's `incognito` while it is `None`).
    async fn set_incognito(
        &self,
        session: &SessionId,
        profile: &crate::incognito::IncognitoProfile,
    ) -> Result<(), StoreError> {
        let mut sessions = self.sessions.lock_unpoisoned();
        let Some((meta, _)) = sessions.get_mut(session) else {
            return Err(StoreError::NotFound {
                session: session.clone(),
            });
        };
        if *meta.incognito.get_or_insert(*profile) == *profile {
            Ok(())
        } else {
            Err(StoreError::Storage {
                message: "the session already has another incognito profile".to_owned(),
            })
        }
    }
}

#[async_trait]
impl ArtifactStore for MemoryStore {
    async fn put(
        &self,
        _session: &SessionId,
        _purpose: ArtifactPurpose,
        _media_type: String,
        _bytes: Vec<u8>,
    ) -> Result<ArtifactRef, StoreError> {
        Err(StoreError::Unsupported {
            what: "memory artifacts".to_owned(),
        })
    }

    async fn get(&self, _artifact: &ArtifactRef) -> Result<Vec<u8>, StoreError> {
        Err(StoreError::Unsupported {
            what: "memory artifacts".to_owned(),
        })
    }
}

/// 内存里的 Artifact（`MemoryStore` 的 artifact 不可用，测试 checkpoint 与落盘时用这个）。
///
/// 与 NodeStore 一样核对会话与大小（缺陷修复 F18：以前只按 id 取、不核对大小，Read 自己造的 `size: 0` 引用在
/// 单测里能读，生产路径上读不回）。
#[derive(Default)]
pub struct MemoryArtifacts {
    objects: Mutex<HashMap<ArtifactId, (ArtifactRef, Vec<u8>)>>,
    next: AtomicU64,
}

impl MemoryArtifacts {
    pub fn count(&self) -> usize {
        self.objects.lock_unpoisoned().len()
    }
}

#[async_trait]
impl ArtifactStore for MemoryArtifacts {
    async fn put(
        &self,
        session: &SessionId,
        purpose: ArtifactPurpose,
        media_type: String,
        bytes: Vec<u8>,
    ) -> Result<ArtifactRef, StoreError> {
        let id = ArtifactId::new(format!(
            "tool-result-{}",
            self.next.fetch_add(1, Ordering::Relaxed) + 1
        ));
        let artifact = ArtifactRef {
            session: session.clone(),
            id: id.clone(),
            purpose,
            media_type,
            size: bytes.len() as u64,
        };
        self.objects
            .lock_unpoisoned()
            .insert(id, (artifact.clone(), bytes));
        Ok(artifact)
    }

    async fn get(&self, artifact: &ArtifactRef) -> Result<Vec<u8>, StoreError> {
        let objects = self.objects.lock_unpoisoned();
        let Some((_, bytes)) = objects
            .get(&artifact.id)
            .filter(|(stored, _)| stored.session == artifact.session)
        else {
            return Err(StoreError::Storage {
                message: format!("artifact {} not found", artifact.id),
            });
        };
        if bytes.len() as u64 != artifact.size {
            return Err(StoreError::Storage {
                message: format!(
                    "artifact {} has {} bytes, expected {}",
                    artifact.id,
                    bytes.len(),
                    artifact.size
                ),
            });
        }
        Ok(bytes.clone())
    }

    async fn find(
        &self,
        session: &SessionId,
        id: &ArtifactId,
    ) -> Result<Option<ArtifactRef>, StoreError> {
        Ok(self
            .objects
            .lock_unpoisoned()
            .get(id)
            .filter(|(stored, _)| &stored.session == session)
            .map(|(stored, _)| stored.clone()))
    }
}

/// 最后一条开启新一轮的输入之后，最后一次回合结束是错误（node-store 按 `turn_usage` 的同一口径）。
fn last_turn_failed(facts: &[Fact]) -> bool {
    let mut failed = false;
    for fact in facts {
        match fact {
            Fact::MessageAppended {
                message: Message::User(user),
            } if crate::user_input::opens_turn(user) => failed = false,
            Fact::TurnEnded { status } => {
                failed = *status == crate::metering::CallStatus::Error;
            }
            _ => {}
        }
    }
    failed
}

/// 最后一次写入的标题（用户改名与生成的标题）。
fn last_title(facts: &[Fact]) -> Option<String> {
    facts.iter().rev().find_map(|fact| match fact {
        Fact::TitleChanged { title } | Fact::TitleGenerated { title, .. } => Some(title.clone()),
        _ => None,
    })
}

/// 第一条人类输入的文字（node-store 取首条真实用户输入的第一个文字 part）。
fn first_prompt(facts: &[Fact]) -> Option<String> {
    facts.iter().find_map(|fact| match fact {
        Fact::MessageAppended {
            message: Message::User(user),
        } if user.origin == crate::message::UserOrigin::Human => {
            user.content.iter().find_map(|block| match block {
                crate::message::ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
        }
        _ => None,
    })
}

#[cfg(test)]
mod acp_tests {
    use super::MemoryStore;
    use crate::ids::SessionId;
    use crate::store::{AcpSessionBinding, StoreQueries as _};

    /// The trait contract: a bound session's config names the binding's agent (pending choices follow in S6).
    #[tokio::test]
    async fn the_acp_config_names_the_bound_agent() {
        let store = MemoryStore::default();
        let session = SessionId::new("s1");
        assert_eq!(store.acp_config(&session).await.unwrap().agent_id, None);
        let binding = AcpSessionBinding {
            agent_id: "mock".to_owned(),
            acp_session_id: "acp-1".to_owned(),
            cwd: "/work".to_owned(),
            launch_key: "key".to_owned(),
        };
        store.set_acp_binding(&session, &binding).await.unwrap();
        assert_eq!(
            store
                .acp_config(&session)
                .await
                .unwrap()
                .agent_id
                .as_deref(),
            Some("mock")
        );
    }
}
