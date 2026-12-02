//! 会话存储与 Artifact 的本地实现：Node CLI 的 `db.sqlite`（docs/specs/rust-cli/README.md §5，
//! 细则见 docs/specs/rust-cli/node-store.md）。
//!
//! 把内核提交的事实映射成 Node 的 session / message / part / session_entry 记录，记录格式与 Node
//! 逐字节一致，Node CLI / App 能读、能续写；不新增表、列或迁移。冷加载从 Node 记录构建内核
//! 形状的消息（活动分支、压缩边界）。
//!
//! 并发：每个进程一个连接，首次使用时打开并补齐迁移；所有数据库访问都在阻塞线程里串行执行
//! （`rust_cli_base::blocking`），不在 async 线程上做同步 IO。
mod append;
mod artifacts;
mod attached_images;
mod compaction;
mod drafts;
mod dream_sources;
mod facts;
mod fork;
mod fork_acp_binding;
mod fork_boundary;
mod fork_clone;
mod fork_execution_worktree;
mod fork_usage_query;
mod fork_usage_rollup;
mod frontend_records;
mod goal_target;
mod goal_verify;
mod ids;
mod import_history;
mod load;
mod marks;
mod node_checkpoints;
mod notices;
mod presence;
mod project_mode;
mod project_rules;
mod query;
mod reconcile_row;
mod repo;
mod rewind;
mod rust_entries;
mod session_deletion;
mod session_inputs;
mod session_tree;
mod shared_context;
mod state;
mod subagent_rows;
mod task_lists;
mod tool_parts;
mod usage;
mod usage_query;
mod usage_stats;
mod usage_v4;
#[allow(dead_code)]
mod workflow_runs;
// The actor session id (`mintActorSessionId`) and its segment sanitiser: one implementation, shared by the
// replay envelope and the workflow driver (W6a), so the detail page opens the session the driver created.
pub use workflow_runs::replay::{
    RunProgressFields, mint_actor_session_id, progress_envelope,
    replay_envelopes as replay_run_envelopes, replay_state as replay_run_state,
    sanitize_id_segment,
};
// The live progress path (9.31): the same projection and envelope the replay folds, so a live run and a cold one agree.
pub use workflow_runs::projection::LiveProjection;
// The session sessions-index row folds the run deltas it forwards (9.61).
pub use workflow_runs::State as WorkflowRunsState;
pub use workflow_runs::delta::apply_all as apply_workflow_run_deltas;
pub use workflow_runs::{
    Envelope as WorkflowRunEnvelope, Limits as WorkflowRunLimits, PRODUCTION as WORKFLOW_RUN_LIMITS,
};
mod workspace_trust;

// 记录格式的纯函数在 node-records（F128）：这里按 `crate::records` 这样的路径照常引用。
use rust_cli_base::sync::LockUnpoisoned;
use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_node_records::{branch, hydrate, keys, mode, records, tool_content};

use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rusqlite::Connection;
use rust_cli_kernel_api::env::WorkspaceRef;
use rust_cli_kernel_api::ids::{ArtifactId, SessionId};
use rust_cli_kernel_api::permission::{PermissionMode, ProjectRules};
use rust_cli_kernel_api::store::{
    AcpSessionBinding, AcpSessionConfig, AppUsageRows, AppUsageSpan, ArtifactPurpose, ArtifactRef,
    ArtifactStore, CommitReceipt, ErasedSessionTree, FactBatch, ForkReceipt, LoadedSession,
    LocalSettings, SessionFilter, SessionFork, SessionKind, SessionMeta, SessionPage, SessionQuery,
    SessionStore, SessionSummary, SessionTreeCounts, StoreError, StoreQueries, TaskUsageTotals,
};
use rust_cli_kernel_api::workspace_trust::TrustKey;
use rust_cli_paths::StoragePaths;
use serde_json::json;

pub use artifacts::uri as artifact_uri;
// W5a (rust-cli-workflow): the dwf_* journal repository and the migrated session database opener.
// Boundary: `dwf` is a repository, not a workflow rule. Its functions take the session connection and
// write Node's rows as given; the engine decides what to write. Only rust-cli-workflow and, in part 2,
// its scheduler use it. Its write functions must keep Node's row format (see its module docs).
pub use ids::{NodeIds, RandomUuids, UuidSource};
pub use repo::dwf;
pub use repo::open::{MIGRATION_LOCK_WAIT, StartupError, open as open_session_database};

/// 本机执行环境的 ID（与入口 crate 相同）。只有它的会话写进本地库；`workspace_id` 为 NULL。
pub const LOCAL_ENVIRONMENT: &str = "local";

pub struct NodeStore {
    paths: StoragePaths,
    /// 记录的时间与随机 id：入口建的同一份 `NodeIds`（带着注入的 Clock）也交给内核（`Ports.ids`），记录与内核
    /// 生成的 ID 同源（F7，审查 R2-11、R1-15；以前本 crate 自带 `RecordSource`）。测试注入固定时钟与顺序 uuid。
    ids: Arc<NodeIds>,
    /// 本进程唯一的连接；首次使用时打开。只在阻塞线程里加锁，锁不跨 await。
    connection: Arc<Mutex<Option<Connection>>>,
    /// 会话库所在的目录已经建好（Node 打开会话库前递归建目录）。并发的第一次调用可能都建一次，建目录是
    /// 幂等的。
    database_dir: AtomicBool,
    /// 会话行的 `version`（Node 写 CLI 版本）：入口给的本工程版本（docs/specs/rust-cli/version.md §4），
    /// node-store 不读自己的包版本。没设时为空串（测试与工具）。
    version: String,
    /// Fork: deferred drafts ([`drafts`]); `None` writes every session at create.
    drafts: Option<Arc<Mutex<drafts::Drafts>>>,
    /// Fork: the session runtime presence rows this process holds ([`presence`]).
    presence: presence::Held,
    /// Fork: whether the retry timer of failed presence releases runs ([`presence`]).
    presence_retry: Arc<std::sync::atomic::AtomicBool>,
}

impl NodeStore {
    pub fn new(paths: StoragePaths, ids: Arc<NodeIds>) -> Self {
        Self {
            paths,
            ids,
            connection: Arc::new(Mutex::new(None)),
            database_dir: AtomicBool::new(false),
            version: String::new(),
            drafts: None,
            presence: presence::Held::default(),
            presence_retry: Arc::default(),
        }
    }

    /// Fork: Node `SqliteSessionStore.close()` for the session runtime presence (specs/fork-rust-agent-parity.md
    /// "Session runtime presence on the shared database"): deletes every presence row this store still holds, inline
    /// on the calling thread. The process entry calls it once the async runtime has shut down, so no session work is
    /// left to write after the rows are gone. A row whose delete fails is logged and left to Node's pid probe.
    pub fn release_presence_blocking(&self) {
        // The connection first (the module's lock order): a release running now settles before the held rows are read.
        let slot = self.connection.lock_unpoisoned();
        let Some(conn) = slot.as_ref() else {
            return;
        };
        if self.presence.lock_unpoisoned().is_empty() {
            return;
        }
        if let Err(error) = presence::release_all(conn, &self.presence) {
            tracing::warn!(
                event = "session_presence.release_all_failed",
                error = %error,
                "releasing the session runtime presence rows failed"
            );
        }
    }

    /// Fork: keep a new top-level interactive session in memory until its first real write, like
    /// the Node agent's deferred prewarm (specs/fork-agent-runtime-selection.md "Draft prewarm in
    /// Rust mode"). Only the app-server turns it on.
    pub fn with_deferred_drafts(mut self) -> Self {
        self.drafts = Some(Arc::default());
        self
    }

    /// [`Self::with_db`] with the drafts locked inside the connection lock; `None` without
    /// deferral.
    async fn with_drafts<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection, &NodeIds, Option<&mut drafts::Drafts>) -> Result<T, StoreError>
            + Send
            + 'static,
    {
        let drafts = self.drafts.clone();
        self.with_db(move |conn, ids| match &drafts {
            Some(drafts) => work(conn, ids, Some(&mut drafts.lock_unpoisoned())),
            None => work(conn, ids, None),
        })
        .await
    }

    /// 新建会话行写入的版本（入口 crate 的 `VERSION`）。
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }

    /// Test support (feature `testing`): makes `session` a worktree session the way the Node agent stores one
    /// (fork migration `9002` columns, `execution_directory` / `execution_branch` set).
    #[cfg(feature = "testing")]
    pub async fn node_worktree_session(
        &self,
        session: &SessionId,
        path: &str,
        branch: &str,
    ) -> Result<(), StoreError> {
        let (session, path, branch) = (
            session.as_str().to_owned(),
            path.to_owned(),
            branch.to_owned(),
        );
        self.with_db(move |conn, _| {
            fork_execution_worktree::node_write(conn, &session, &path, &branch)
        })
        .await
    }

    /// 在阻塞线程里用连接执行 `work`；连接不存在时先打开并补齐迁移。
    async fn with_db<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection, &NodeIds) -> Result<T, StoreError> + Send + 'static,
    {
        let connection = self.connection.clone();
        let ids = self.ids.clone();
        let path = self.paths.database().as_path().to_path_buf();
        // 缺陷修复 R2-8：目录原来在阻塞线程里直接用 std::fs 建，豁免理由“rust-cli-fs 没有建目录的函数”已经
        // 过时；现在经 fs 的唯一入口，打开连接之前建一次。
        if !self.database_dir.load(Ordering::Acquire) {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                rust_cli_fs::create_dir_all(parent).await.map_err(storage)?;
            }
            self.database_dir.store(true, Ordering::Release);
        }
        rust_cli_base::blocking(move || {
            // 上一次在持锁时 panic：rusqlite 的事务在展开时已回滚，连接仍可用。
            let mut slot = connection.lock_unpoisoned();
            let conn = match &mut *slot {
                Some(conn) => conn,
                empty => empty.insert(open_database(&path, ids.now_ms())?),
            };
            work(conn, ids.as_ref())
        })
        .await
        .map_err(storage)?
    }
}

fn open_database(path: &Path, now_ms: u64) -> Result<Connection, StoreError> {
    let (conn, _) =
        repo::open::open(path, repo::open::MIGRATION_LOCK_WAIT, now_ms).map_err(storage)?;
    Ok(conn)
}

pub(crate) fn storage<E: Display + 'static>(error: E) -> StoreError {
    // Fork: a write that a 0025 purge trigger aborted is typed (specs/fork-rust-agent-parity.md "Session runtime
    // presence on the shared database"). The rusqlite error may sit inside an anyhow chain whose display is a
    // context line, so the error itself is inspected, never its text.
    let any: &dyn std::any::Any = &error;
    let deleting = any
        .downcast_ref::<rusqlite::Error>()
        .is_some_and(presence::is_deleting)
        || any.downcast_ref::<anyhow::Error>().is_some_and(|error| {
            error.chain().any(|cause| {
                cause
                    .downcast_ref::<rusqlite::Error>()
                    .is_some_and(presence::is_deleting)
            })
        });
    if deleting {
        return StoreError::Deleting;
    }
    StoreError::Storage {
        message: error.to_string(),
    }
}

/// 仓储错误（rusqlite / anyhow）统一成 `StoreError::Storage`。
pub(crate) trait OrStorage<T> {
    fn storage(self) -> Result<T, StoreError>;
}

impl<T, E: Display + 'static> OrStorage<T> for Result<T, E> {
    fn storage(self) -> Result<T, StoreError> {
        self.map_err(storage)
    }
}

fn create_input(meta: &SessionMeta, version: &str) -> Result<repo::sessions::Create, StoreError> {
    if meta.workspace.environment.as_str() != LOCAL_ENVIRONMENT {
        return Err(facts::unsupported("sessions of a remote environment"));
    }
    let directory = meta.workspace.root.as_str();
    let task_type = match meta.kind {
        SessionKind::Interactive => None,
        SessionKind::Subagent => Some("subagent_child"),
        SessionKind::Fork => Some("fork"),
    };
    // fork 的标题是原会话标题的数字后缀形式（specs/fork-rust-fork-title.md），来源同 Node `buildForkedSessionInput`：generated。其余会话
    // 标题为空时记为 default；首条真实输入按 Node `titleFromInput` 补上（append）。
    let title_source = if meta.kind == SessionKind::Fork {
        "generated"
    } else if meta.title.is_empty() {
        "default"
    } else {
        "first_input"
    };
    Ok(repo::sessions::Create {
        id: meta.id.as_str().to_owned(),
        project_id: ids::project_id(directory),
        workspace_id: None,
        parent_id: meta.parent.as_ref().map(|p| p.as_str().to_owned()),
        trace_id: Some(meta.trace.as_str().to_owned()),
        task_type: task_type.map(str::to_owned),
        slug: ids::slugify(meta.id.as_str()),
        directory: directory.to_owned(),
        path: Some(directory.to_owned()),
        title: meta.title.clone(),
        title_source: Some(title_source.to_owned()),
        version: version.to_owned(),
        // Node 写 `config.mode ?? "build"`；内核随后提交的 ModeChanged 会更新它。
        permission: Some(json!({"mode": "build"})),
        time_created: Some(i64::try_from(meta.created_at_ms).unwrap_or(i64::MAX)),
        incognito: meta.incognito.as_ref().map(IncognitoProfile::to_stored),
    })
}

#[async_trait]
impl SessionStore for NodeStore {
    async fn create(&self, meta: SessionMeta) -> Result<(), StoreError> {
        let input = create_input(&meta, &self.version)?;
        let deferred = meta.kind == SessionKind::Interactive && meta.parent.is_none();
        self.with_drafts(move |conn, ids, drafts| {
            // Under the drafts lock, a draft never shadows a stored row: a create of a stored id
            // upserts as before, and whether a repeated create is refused is the protocol's rule.
            if let Some(drafts) = drafts
                && deferred
                && repo::sessions::get(conn, &input.id).storage()?.is_none()
            {
                drafts.hold(input);
                return Ok(());
            }
            let now = i64::try_from(ids.now_ms()).unwrap_or(i64::MAX);
            repo::sessions::create(conn, &input, now).storage()
        })
        .await
    }

    async fn commit(
        &self,
        session: &SessionId,
        batch: FactBatch,
    ) -> Result<CommitReceipt, StoreError> {
        let session = session.clone();
        self.with_drafts(move |conn, ids, drafts| {
            if let Some(drafts) = drafts
                && let Some(receipt) = drafts::commit(conn, drafts, &session, &batch, ids)?
            {
                return Ok(receipt);
            }
            facts::commit(conn, &session, &batch, ids)
        })
        .await
    }

    async fn load(&self, session: &SessionId) -> Result<LoadedSession, StoreError> {
        let id = session.clone();
        let (mut loaded, checkpoints) = self.with_db(move |conn, _| load::load(conn, &id)).await?;
        fork_execution_worktree::run_in_worktree(self, session, &mut loaded).await?;
        loaded.checkpoints = node_checkpoints::resolve(self.paths.artifacts(), checkpoints).await;
        // Fork: artifact-backed App images (file IO, so not on the database thread).
        attached_images::resolve(self, &mut loaded.messages).await;
        Ok(loaded)
    }

    async fn list(&self, filter: SessionFilter) -> Result<Vec<SessionSummary>, StoreError> {
        self.with_db(move |conn, _| load::list(conn, &filter)).await
    }

    async fn shared_context(
        &self,
        session: &SessionId,
        context_id: &str,
    ) -> Result<Option<rust_cli_kernel_api::store::SharedContextText>, StoreError> {
        let (session, context) = (session.as_str().to_owned(), context_id.to_owned());
        self.with_db(move |conn, _| shared_context::text(conn, &session, &context))
            .await
    }

    /// 跨会话的入站与回执（cross-session.md §2.2）：只读。
    async fn entries(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<(String, serde_json::Value)>, StoreError> {
        let (session, kind) = (session.as_str().to_owned(), kind.to_owned());
        self.with_db(move |conn, _| rust_entries::kind_entries(conn, &session, &kind))
            .await
    }

    /// ← 项目页与 `/resume` 页的会话（修复线 F29，node-store.md §5.1）。
    async fn query_sessions(&self, query: SessionQuery) -> Result<SessionPage, StoreError> {
        self.with_db(move |conn, _| query::query(conn, &query))
            .await
    }

    /// Node `setCustomSessionTitle`（node-store.md §5.1）。
    async fn rename(&self, session: &SessionId, title: &str) -> Result<(), StoreError> {
        let (session, title) = (session.clone(), title.to_owned());
        self.with_drafts(move |conn, ids, drafts| {
            if let Some(drafts) = drafts {
                drafts::persist(conn, drafts, &session, ids)?;
            }
            query::rename(conn, &session, &title, ids.now_ms())
        })
        .await
    }

    /// Node `softDeleteSession`（node-store.md §5.1）。Fork: a draft is dropped, like Node's
    /// disposal of a deferred runtime (no row is written).
    async fn delete(&self, session: &SessionId) -> Result<(), StoreError> {
        let session = session.clone();
        self.with_drafts(move |conn, ids, drafts| {
            if let Some(drafts) = drafts
                && (drafts.discard(session.as_str()) || drafts.was_dropped(session.as_str()))
            {
                return Ok(());
            }
            query::delete(conn, &session, ids.now_ms())
        })
        .await
    }

    /// Node `/fork` 的新会话，一个事务写完（docs/specs/rust-cli/node-store.md §4.8）。
    async fn fork(&self, fork: SessionFork) -> Result<ForkReceipt, StoreError> {
        self.with_db(move |conn, ids| fork::fork(conn, &fork, ids))
            .await
    }
}

#[async_trait]
impl LocalSettings for NodeStore {
    /// 本机项目规则集（Node `getProjectPermission`）；项目 ID 由工作区根按 Node 规则算出。
    async fn project_rules(&self, workspace: &WorkspaceRef) -> Result<ProjectRules, StoreError> {
        let project = ids::project_id(workspace.root.as_str());
        self.with_db(move |conn, _| project_rules::read(conn, &project))
            .await
    }

    /// Node 群协作会话自己的规则集（修复线 F2，`project_rules::session_read`）。
    async fn session_rules(&self, session: &SessionId) -> Result<Option<ProjectRules>, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| project_rules::session_read(conn, &session))
            .await
    }

    /// `/permissions` 的修改（docs/specs/rust-cli/tui-manage.md §1.1）：项目 ID 同 [`Self::project_rules`]。
    async fn change_project_rules(
        &self,
        workspace: &WorkspaceRef,
        change: rust_cli_kernel_api::store::ProjectRulesChange,
    ) -> Result<ProjectRules, StoreError> {
        let project = ids::project_id(workspace.root.as_str());
        self.with_db(move |conn, ids| project_rules::change(conn, &project, ids.now_ms(), &change))
            .await
    }

    /// 本机项目的持久模式（Node `getProjectPermissionMode`，docs/specs/rust-cli/config.md §2.2）。
    async fn project_mode(
        &self,
        workspace: &WorkspaceRef,
    ) -> Result<Option<PermissionMode>, StoreError> {
        let project = ids::project_id(workspace.root.as_str());
        self.with_db(move |conn, _| project_mode::read(conn, &project))
            .await
    }

    /// 工作区信任（docs/specs/rust-cli/workspace-trust.md §2.3）：候选里第一个有记录的键。
    async fn trusted_workspace(
        &self,
        candidates: &[TrustKey],
    ) -> Result<Option<TrustKey>, StoreError> {
        let candidates = candidates.to_vec();
        self.with_db(move |conn, _| workspace_trust::find(conn, &candidates))
            .await
    }

    /// 记下工作区已信任（upsert；不在会话事务里）。
    async fn trust_workspace(&self, key: &TrustKey) -> Result<(), StoreError> {
        let key = key.clone();
        self.with_db(move |conn, ids| workspace_trust::record(conn, &key, ids.now_ms()))
            .await
    }
}

#[async_trait]
impl StoreQueries for NodeStore {
    /// `/usage` 的 API 时长（docs/specs/rust-cli/usage.md §4）。
    async fn metering(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::SessionMetering, StoreError> {
        let session = session.clone();
        self.with_db(move |conn, _| {
            facts::live_session(conn, &session)?;
            usage_query::metering(conn, session.as_str())
        })
        .await
    }

    /// footer 的请求统计（usage.md §4.1，修复线 F27）：本会话完成的主回合请求的聚合。
    async fn request_stats(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::metering::RequestStats, StoreError> {
        let session = session.clone();
        self.with_db(move |conn, _| {
            facts::live_session(conn, &session)?;
            usage_stats::request_stats(conn, session.as_str())
        })
        .await
    }

    /// 活动统计的原始聚合（usage.md §5.2）。
    async fn activity(
        &self,
        query: rust_cli_kernel_api::metering::ActivityQuery,
    ) -> Result<rust_cli_kernel_api::metering::ActivityStats, StoreError> {
        self.with_db(move |conn, _| usage_query::activity(conn, &query))
            .await
    }

    /// 前端记录（缺口 G2）：原样写成 `session_entry`，不在会话事务里（记录不是会话状态）。
    async fn put_record(
        &self,
        session: &SessionId,
        record: &rust_cli_kernel_api::store::FrontendRecord,
    ) -> Result<(), StoreError> {
        let (session, record) = (session.clone(), record.clone());
        self.with_drafts(move |conn, ids, drafts| {
            if let Some(drafts) = drafts
                && drafts::put_record(conn, drafts, &session, &record, ids)?
            {
                return Ok(());
            }
            frontend_records::put(conn, session.as_str(), &record, ids.now_ms())
        })
        .await
    }

    async fn records(
        &self,
        session: &SessionId,
        kind: &str,
    ) -> Result<Vec<rust_cli_kernel_api::store::FrontendRecord>, StoreError> {
        let (session, kind) = (session.as_str().to_owned(), kind.to_owned());
        self.with_drafts(move |conn, _, drafts| {
            if let Some(held) = drafts.and_then(|drafts| drafts.records(&session, &kind)) {
                return Ok(held);
            }
            frontend_records::list(conn, &session, &kind)
        })
        .await
    }

    async fn settled_input(
        &self,
        session: &SessionId,
        command: &rust_cli_kernel_api::ids::CommandId,
    ) -> Result<Option<rust_cli_kernel_api::store::SettledInput>, StoreError> {
        let (session, command) = (session.as_str().to_owned(), command.clone());
        self.with_db(move |conn, _| session_inputs::settled(conn, &session, &command))
            .await
    }

    async fn session_tree_counts(
        &self,
        root_ids: Vec<String>,
    ) -> Result<SessionTreeCounts, StoreError> {
        self.with_db(move |conn, _| session_tree::count_tree(conn, &root_ids))
            .await
    }

    async fn session_tree_ids(&self, root_ids: Vec<String>) -> Result<Vec<String>, StoreError> {
        self.with_db(move |conn, _| session_tree::list_tree_ids(conn, &root_ids))
            .await
    }

    /// Fork: the persisted subagent children of `root` (the agents crate's notice forwarders).
    async fn subagent_child_ids(&self, root: &SessionId) -> Result<Vec<SessionId>, StoreError> {
        let root = root.as_str().to_owned();
        let ids = self
            .with_db(move |conn, _| session_tree::list_subagent_child_ids(conn, &root))
            .await?;
        Ok(ids.into_iter().map(SessionId::new).collect())
    }

    async fn session_tree_ids_with_surviving_children(
        &self,
        root_ids: Vec<String>,
    ) -> Result<Vec<String>, StoreError> {
        self.with_db(move |conn, _| {
            session_tree::list_tree_ids_with_surviving_children(conn, &root_ids)
        })
        .await
    }

    async fn register_runtime(
        &self,
        session: &SessionId,
    ) -> Result<rust_cli_kernel_api::store::RuntimePresence, StoreError> {
        let owner = presence::owner(&self.ids);
        // The guard exists before the insert is queued: a caller dropped at the await below releases the row, or
        // the insert sees the released entry and is skipped ([`presence`]).
        presence::pending(&self.presence, session.as_str(), &owner);
        let release = presence::Release {
            connection: self.connection.clone(),
            held: self.presence.clone(),
            retrying: self.presence_retry.clone(),
            session: session.as_str().to_owned(),
            owner: owner.clone(),
        };
        let guard = rust_cli_kernel_api::store::RuntimePresence::new(move || {
            release.run();
        });
        let held = self.presence.clone();
        let id = session.as_str().to_owned();
        let registered = self
            .with_db(move |conn, _| presence::register(conn, &held, &id, &owner))
            .await?;
        Ok(if registered {
            guard
        } else {
            // The entry is forgotten: dropping the guard is a no-op.
            drop(guard);
            rust_cli_kernel_api::store::RuntimePresence::none()
        })
    }

    async fn assert_not_deleting(&self, sessions: &[SessionId]) -> Result<(), StoreError> {
        if sessions.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = sessions.iter().map(|id| id.as_str().to_owned()).collect();
        self.with_db(move |conn, _| presence::assert_not_deleting(conn, &ids))
            .await
    }

    async fn inspect_session_deletion(
        &self,
        root: &SessionId,
    ) -> Result<rust_cli_kernel_api::session_deletion::SessionDeletionSnapshot, StoreError> {
        let root = root.as_str().to_owned();
        let held = self.presence.clone();
        self.with_db(move |conn, _| session_deletion::inspect(conn, &root, &held))
            .await
    }

    async fn begin_session_deletion(
        &self,
        root: &SessionId,
        revision: &str,
        operation_id: &str,
        retained: &[(SessionId, String)],
    ) -> Result<rust_cli_kernel_api::session_deletion::DeletionBegin, StoreError> {
        let root = root.as_str().to_owned();
        let revision = revision.to_owned();
        let operation_id = operation_id.to_owned();
        let retained: Vec<(String, String)> = retained
            .iter()
            .map(|(session, artifact)| (session.as_str().to_owned(), artifact.clone()))
            .collect();
        let held = self.presence.clone();
        self.with_db(move |conn, _| {
            session_deletion::begin(conn, &root, &revision, &operation_id, &retained, &held)
        })
        .await
    }

    async fn complete_session_deletion(&self, root: &SessionId) -> Result<(), StoreError> {
        let root = root.as_str().to_owned();
        self.with_db(move |conn, _| session_deletion::complete(conn, &root))
            .await
    }

    async fn list_owned_session_trees(
        &self,
        roots: &[SessionId],
    ) -> Result<Vec<(SessionId, Vec<SessionId>)>, StoreError> {
        let roots: Vec<String> = roots.iter().map(|id| id.as_str().to_owned()).collect();
        let trees = self
            .with_db(move |conn, _| session_deletion::owned_trees(conn, &roots))
            .await?;
        Ok(trees
            .into_iter()
            .map(|(root, ids)| {
                (
                    SessionId::new(root),
                    ids.into_iter().map(SessionId::new).collect(),
                )
            })
            .collect())
    }

    async fn list_artifact_referrers(
        &self,
        sessions: &[SessionId],
    ) -> Result<Vec<(SessionId, Vec<SessionId>)>, StoreError> {
        let targets: Vec<String> = sessions.iter().map(|id| id.as_str().to_owned()).collect();
        let referrers = self
            .with_db(move |conn, _| session_deletion::artifact_referrers(conn, &targets))
            .await?;
        Ok(referrers
            .into_iter()
            .map(|(target, ids)| {
                (
                    SessionId::new(target),
                    ids.into_iter().map(SessionId::new).collect(),
                )
            })
            .collect())
    }

    async fn purge_session_rows(&self, sessions: &[SessionId]) -> Result<(), StoreError> {
        let sessions: Vec<String> = sessions.iter().map(|id| id.as_str().to_owned()).collect();
        self.with_db(move |conn, _| session_deletion::purge_rows(conn, &sessions))
            .await
    }

    async fn erase_session_tree(
        &self,
        root_ids: Vec<String>,
    ) -> Result<ErasedSessionTree, StoreError> {
        self.with_drafts(move |conn, ids, drafts| {
            if let Some(drafts) = drafts {
                for id in &root_ids {
                    drafts.discard(id);
                }
            }
            session_tree::delete_tree(conn, &root_ids, ids)
        })
        .await
    }

    /// Fork: the App Usage read path behind `v4/usage/stats` — rollup first, raw tables as the
    /// fallback (SQL copied from the Node agent so both agents read the shared db.sqlite the
    /// same way).
    async fn app_usage(&self, span: AppUsageSpan) -> Result<AppUsageRows, StoreError> {
        self.with_db(move |conn, ids| {
            fork_usage_query::query_with_rollup(conn, &span, ids.now_ms())
        })
        .await
    }

    /// Fork: the per-session incremental totals behind `v4/conversation/usage`.
    async fn task_usage(&self, session: &SessionId) -> Result<TaskUsageTotals, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| usage_v4::task_usage(conn, &session))
            .await
    }

    /// Fork: the App's subagent directory, the parent document.
    async fn subagent_rows(&self, session: &SessionId) -> Result<serde_json::Value, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| subagent_rows::parent_rows(conn, &session))
            .await
    }

    /// Fork: the child rows for the collected candidate ids, resolved by id (Node `getSession`).
    async fn subagent_children(&self, ids: Vec<String>) -> Result<serde_json::Value, StoreError> {
        self.with_db(move |conn, _| subagent_rows::child_rows(conn, &ids))
            .await
    }

    /// Fork: the stored row behind the session-list reconcile, soft-deleted rows included.
    async fn reconcile_row(
        &self,
        session: &SessionId,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| reconcile_row::row(conn, &session))
            .await
    }

    async fn import_history(
        &self,
        session: &SessionId,
        history: &rust_cli_kernel_api::store::ImportedHistory,
    ) -> Result<(), StoreError> {
        let session = session.clone();
        let history = history.clone();
        self.with_drafts(move |conn, ids, drafts| {
            let now = i64::try_from(ids.now_ms()).unwrap_or(i64::MAX);
            // A draft gets its row in the same transaction as the import, so a failed import leaves no half-written
            // session behind.
            if let Some(drafts) = drafts
                && drafts.is_draft(session.as_str())
            {
                return drafts::materialize(conn, drafts, &session, ids, |tx| {
                    import_history::write(tx, &session, &history, now)
                });
            }
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .storage()?;
            import_history::write(&tx, &session, &history, now)?;
            tx.commit().storage()
        })
        .await
    }

    async fn import_shared_context(
        &self,
        session: &SessionId,
        import: &rust_cli_kernel_api::store::SharedContextImport,
    ) -> Result<(), StoreError> {
        let session = session.clone();
        let import = import.clone();
        self.with_drafts(move |conn, ids, drafts| {
            let now = i64::try_from(ids.now_ms()).unwrap_or(i64::MAX);
            if let Some(drafts) = drafts
                && drafts.is_draft(session.as_str())
            {
                return drafts::materialize(conn, drafts, &session, ids, |tx| {
                    shared_context::write(tx, &session, &import, now)
                });
            }
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .storage()?;
            shared_context::write(&tx, &session, &import, now)?;
            tx.commit().storage()
        })
        .await
    }

    async fn shared_context_state(
        &self,
        session: &SessionId,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| shared_context::state(conn, &session))
            .await
    }

    async fn transition_shared_context(
        &self,
        session: &SessionId,
        transition: &rust_cli_kernel_api::store::SharedContextTransition,
    ) -> Result<bool, StoreError> {
        let session = session.clone();
        let transition = transition.clone();
        self.with_db(move |conn, ids| {
            let now = i64::try_from(ids.now_ms()).unwrap_or(i64::MAX);
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .storage()?;
            let moved = shared_context::transition(&tx, &session, &transition, now)?;
            tx.commit().storage()?;
            Ok(moved)
        })
        .await
    }

    async fn is_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        Ok(self
            .drafts
            .as_ref()
            .is_some_and(|drafts| drafts.lock_unpoisoned().is_draft(session.as_str())))
    }

    async fn discard_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        Ok(self
            .drafts
            .as_ref()
            .is_some_and(|drafts| drafts.lock_unpoisoned().discard(session.as_str())))
    }

    async fn is_rowless_draft(&self, session: &SessionId) -> Result<bool, StoreError> {
        Ok(self.drafts.as_ref().is_some_and(|drafts| {
            let drafts = drafts.lock_unpoisoned();
            drafts.is_draft(session.as_str()) || drafts.was_dropped(session.as_str())
        }))
    }

    async fn persist_for_input(
        &self,
        session: &SessionId,
        input: &str,
    ) -> Result<rust_cli_kernel_api::store::Admission, StoreError> {
        let session = session.clone();
        let input = input.to_owned();
        self.with_drafts(move |conn, ids, drafts| match drafts {
            Some(drafts) => drafts::persist_for_input(conn, drafts, &session, ids, &input),
            None => Ok(Default::default()),
        })
        .await
    }

    /// Fork (slice 5): the rows a dream's session filter reads (Node `listSessions()`).
    async fn dream_sources(
        &self,
    ) -> Result<Vec<rust_cli_kernel_api::dream::DreamSource>, StoreError> {
        self.with_db(|conn, _| dream_sources::dream_sources(conn))
            .await
    }

    /// Fork: the workspace key the row is listed under (Node `workspaceID ?? directory`).
    async fn session_workspace_key(
        &self,
        session: &SessionId,
    ) -> Result<Option<String>, StoreError> {
        let session = session.as_str().to_owned();
        // Fork: a draft answers what its row will hold, so the projection opened before the row lists it rightly.
        self.with_drafts(move |conn, _, drafts| {
            if let Some(key) = drafts.and_then(|drafts| drafts.workspace_key(&session)) {
                return Ok(Some(key));
            }
            fork_execution_worktree::workspace_key(conn, &session)
        })
        .await
    }

    async fn session_workspace(
        &self,
        session: &SessionId,
    ) -> Result<Option<rust_cli_kernel_api::store::SessionWorkspace>, StoreError> {
        let session = session.as_str().to_owned();
        self.with_drafts(move |conn, _, drafts| {
            if let Some(workspace) = drafts.and_then(|drafts| drafts.workspace(&session)) {
                return Ok(Some(workspace));
            }
            fork_execution_worktree::workspace(conn, &session)
        })
        .await
    }

    /// Fork: the session's execution worktree (`execution_directory`, `execution_branch`).
    async fn execution_worktree(
        &self,
        session: &SessionId,
    ) -> Result<Option<rust_cli_kernel_api::store::ExecutionWorktree>, StoreError> {
        let session = session.as_str().to_owned();
        self.with_drafts(move |conn, _, drafts| {
            if let Some(held) = drafts.and_then(|drafts| drafts.execution(&session)) {
                return Ok(held);
            }
            fork_execution_worktree::read(conn, &session)
        })
        .await
    }

    /// Fork: stores the execution worktree once (Node `coalesce`).
    async fn set_execution_worktree(
        &self,
        session: &SessionId,
        path: &rust_cli_kernel_api::env::EnvPath,
        branch: Option<&str>,
    ) -> Result<(), StoreError> {
        let (session, path) = (session.as_str().to_owned(), path.as_str().to_owned());
        let branch = branch.map(str::to_owned);
        // Fork: a draft has no row yet; it keeps the worktree and writes it with the row (Node holds
        // `executionWorktree` in the runtime config until `persistSession`).
        self.with_drafts(move |conn, _, drafts| {
            if let Some(drafts) = drafts
                && drafts::set_execution(
                    conn,
                    drafts,
                    &SessionId::new(&session),
                    &path,
                    branch.as_deref(),
                )?
            {
                return Ok(());
            }
            fork_execution_worktree::write(conn, &session, &path, branch.as_deref())
        })
        .await
    }

    /// Fork: the session's ACP binding (Node `fork_acp_session_binding`); `None` without a row or without the tables.
    async fn acp_binding(
        &self,
        session: &SessionId,
    ) -> Result<Option<AcpSessionBinding>, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| fork_acp_binding::binding(conn, &session))
            .await
    }

    /// Fork: upserts the binding and moves the pending choices of the same agent into it (Node `write`).
    async fn set_acp_binding(
        &self,
        session: &SessionId,
        binding: &AcpSessionBinding,
    ) -> Result<(), StoreError> {
        let session = session.as_str().to_owned();
        let binding = binding.clone();
        self.with_db(move |conn, ids| {
            fork_acp_binding::set_binding(conn, &session, &binding, ids.now_ms())
        })
        .await
    }

    /// Fork: deletes the binding, its config and the pending choices (Node `clear`).
    async fn clear_acp_binding(&self, session: &SessionId) -> Result<(), StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| fork_acp_binding::clear(conn, &session))
            .await
    }

    /// Fork: the session's ACP config state (Node `readConfig`).
    async fn acp_config(&self, session: &SessionId) -> Result<AcpSessionConfig, StoreError> {
        let session = session.as_str().to_owned();
        self.with_db(move |conn, _| fork_acp_binding::config(conn, &session))
            .await
    }

    /// Fork: replaces the offered options of an existing binding (Node `writeOffered`).
    async fn set_acp_offered(
        &self,
        session: &SessionId,
        offered: &serde_json::Value,
    ) -> Result<(), StoreError> {
        let session = session.as_str().to_owned();
        let offered = offered.clone();
        self.with_db(move |conn, ids| {
            fork_acp_binding::set_offered(conn, &session, &offered, ids.now_ms())
        })
        .await
    }

    /// Fork: sets one chosen config value (Node `writeChoice`).
    async fn set_acp_choice(
        &self,
        session: &SessionId,
        agent_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<(), StoreError> {
        let session = session.as_str().to_owned();
        let (agent_id, config_id, value) =
            (agent_id.to_owned(), config_id.to_owned(), value.to_owned());
        self.with_db(move |conn, ids| {
            fork_acp_binding::set_choice(
                conn,
                &session,
                &agent_id,
                &config_id,
                &value,
                ids.now_ms(),
            )
        })
        .await
    }

    /// Fork: freezes the incognito profile of a reserved row once (`fork_incognito` while NULL).
    async fn set_incognito(
        &self,
        session: &SessionId,
        profile: &rust_cli_kernel_api::incognito::IncognitoProfile,
    ) -> Result<(), StoreError> {
        let (id, profile) = (session.clone(), *profile);
        self.with_db(move |conn, _| {
            if !repo::sessions::has_incognito_column(conn).map_err(storage)? {
                return Err(StoreError::Unsupported {
                    what: "the fork_incognito column".to_owned(),
                });
            }
            let stored = repo::sessions::freeze_incognito(conn, id.as_str(), &profile.to_stored())
                .map_err(storage)?
                .ok_or_else(|| StoreError::NotFound {
                    session: id.clone(),
                })?;
            let stored = stored
                .map(|text| rust_cli_kernel_api::incognito::IncognitoProfile::from_stored(&text));
            if stored == Some(profile) {
                Ok(())
            } else {
                Err(StoreError::Storage {
                    message: "the session already has another incognito profile".to_owned(),
                })
            }
        })
        .await
    }
}

#[async_trait]
impl ArtifactStore for NodeStore {
    async fn put(
        &self,
        session: &SessionId,
        purpose: ArtifactPurpose,
        media_type: String,
        bytes: Vec<u8>,
    ) -> Result<ArtifactRef, StoreError> {
        let artifact = ArtifactRef {
            session: session.clone(),
            id: ArtifactId::new(artifacts::artifact_id(&self.ids.uuid())),
            purpose,
            media_type,
            size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        };
        let path = artifacts::path(self.paths.artifacts(), &artifact);
        let options = rust_cli_fs::WriteOptions {
            mode: rust_cli_fs::FileMode::Default,
            temp_name: rust_cli_fs::TempName::Hidden,
            parent: rust_cli_fs::ParentDir::Create,
            rename_retry: &[],
        };
        // 临时文件写完、fsync、rename 之后才返回引用：拿到引用的一方读到的一定是完整内容。
        rust_cli_fs::atomic_write(path.as_path(), &bytes, options)
            .await
            .map_err(storage)?;
        Ok(artifact)
    }

    async fn get(&self, artifact: &ArtifactRef) -> Result<Vec<u8>, StoreError> {
        let path: PathBuf = artifacts::path(self.paths.artifacts(), artifact)
            .as_path()
            .to_path_buf();
        // 缺陷修复 R2-8：原来在阻塞线程里直接 std::fs::read，豁免理由“rust-cli-fs 还没有读文件的函数”已经
        // 过时；现在经 fs 的 `read_optional`。
        let bytes = match rust_cli_fs::read_optional(&path).await.map_err(storage)? {
            Some(bytes) => Some(bytes),
            // Node 写的产物（checkpoint，修复线 F12）用 Node 的文件名：按 Node 的读法找含 artifact id 的文件。
            None => node_checkpoints::read_node_named(self.paths.artifacts(), artifact).await?,
        }
        .ok_or_else(|| storage(format!("artifact {} is missing", artifact.id)))?;
        if u64::try_from(bytes.len()).ok() != Some(artifact.size) {
            return Err(storage(format!(
                "artifact {} has {} bytes, expected {}",
                artifact.id,
                bytes.len(),
                artifact.size
            )));
        }
        Ok(bytes)
    }

    /// 修复线 F18：Read 读落盘位置时按会话与 id 找回引用（大小、用途、类型取自文件），再经 `get` 核对大小。
    async fn find(
        &self,
        session: &SessionId,
        id: &ArtifactId,
    ) -> Result<Option<ArtifactRef>, StoreError> {
        artifacts::find(self.paths.artifacts(), session, id).await
    }

    fn local_path(&self, artifact: &ArtifactRef) -> Option<PathBuf> {
        Some(
            artifacts::path(self.paths.artifacts(), artifact)
                .as_path()
                .to_path_buf(),
        )
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "records_tests.rs"]
mod records_tests;

#[cfg(test)]
#[path = "records_tools_tests.rs"]
mod records_tools_tests;

#[cfg(test)]
#[path = "hydrate_tests.rs"]
mod hydrate_tests;

#[cfg(test)]
#[path = "external_tools_tests.rs"]
mod external_tools_tests;

#[cfg(test)]
#[path = "openai_reasoning_tests.rs"]
mod openai_reasoning_tests;

#[cfg(test)]
#[path = "title_tests.rs"]
mod title_tests;

#[cfg(test)]
#[path = "epilogue_start_tests.rs"]
mod epilogue_start_tests;
#[cfg(test)]
#[path = "group_scope_tests.rs"]
mod group_scope_tests;
#[cfg(test)]
#[path = "quote_intent_tests.rs"]
mod quote_intent_tests;

#[cfg(test)]
#[path = "goal_target_tests.rs"]
mod goal_target_tests;

#[cfg(test)]
#[path = "goal_verify_tests.rs"]
mod goal_verify_tests;

#[cfg(test)]
#[path = "user_image_tests.rs"]
mod user_image_tests;

#[cfg(test)]
#[path = "compat_tests.rs"]
mod compat_tests;

#[cfg(test)]
#[path = "node_checkpoints_tests.rs"]
mod node_checkpoints_tests;

#[cfg(test)]
#[path = "artifacts_find_tests.rs"]
mod artifacts_find_tests;

#[cfg(test)]
#[path = "model_connection_tests.rs"]
mod model_connection_tests;

#[cfg(test)]
#[path = "resume_sentinel_tests.rs"]
mod resume_sentinel_tests;

#[cfg(test)]
#[path = "frontend_records_tests.rs"]
mod frontend_records_tests;

#[cfg(test)]
#[path = "incognito_tests.rs"]
mod incognito_tests;
