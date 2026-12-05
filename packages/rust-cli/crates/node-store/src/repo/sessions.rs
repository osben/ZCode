// 复制自 apps/zcode-cli-rust/crates/state/src/node/sessions.rs 与 session_update.rs（feat/rs 79b6691c55）。
//! `session` 行（Node `repositories/sessions.ts`，docs/specs/rust-m11-node-storage.md §4）。
//!
//! 与复制来源的差异：只保留本 crate 用到的列与操作；`createSession` 的 insert 列与 Node 当前
//! 源码一致（不再列出 `time_archived`）。
use rusqlite::{Connection, OptionalExtension, Row, params, types::Value as Sql};
use rust_cli_base::js::json::encode;
use serde_json::Value;

/// 存储形态的 Node `SessionInfo`（本 crate 读取的列）。
#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    pub id: String,
    pub workspace_id: Option<String>,
    pub parent_id: Option<String>,
    pub trace_id: Option<String>,
    pub task_type: String,
    pub directory: String,
    pub title: String,
    /// Node `titleSource`; NULL reads as `first_input` (the CAS guard's `coalesce`).
    pub title_source: Option<String>,
    pub revert: Option<Value>,
    pub permission: Option<Value>,
    pub time_created: i64,
    pub time_updated: i64,
    pub time_deleted: Option<i64>,
    /// Node `lastOutcome` of the last finished turn (`completed` / `interrupted` / `error`).
    pub last_outcome: Option<String>,
    /// Fork: `fork_incognito`, the stored incognito profile JSON (NULL for a normal session, and when the database
    /// has no such column).
    pub incognito: Option<String>,
}

/// Node `CreateSessionInput`（本 crate 写入的成员）。
#[derive(Clone, Debug, Default)]
pub struct Create {
    pub id: String,
    pub project_id: String,
    pub workspace_id: Option<String>,
    pub parent_id: Option<String>,
    pub trace_id: Option<String>,
    pub task_type: Option<String>,
    pub slug: String,
    pub directory: String,
    pub path: Option<String>,
    pub title: String,
    pub title_source: Option<String>,
    pub version: String,
    pub permission: Option<Value>,
    pub time_created: Option<i64>,
    /// Fork: the incognito profile JSON for `fork_incognito`, set once (a later create keeps the stored value).
    pub incognito: Option<String>,
}

/// Node `UpdateSessionInput`（本 crate 写入的成员）。
#[derive(Clone, Debug, Default)]
pub struct Update {
    pub id: String,
    pub title: Option<String>,
    pub expected_title_sources: Vec<String>,
    pub title_source: Option<String>,
    /// 生成标题时的首条输入（Node `titleMessageID`）。
    pub title_message_id: Option<String>,
    pub revert: Option<Value>,
    pub permission: Option<Value>,
    /// Node `lastOutcome`：completed / interrupted / error。
    pub last_outcome: Option<String>,
    pub time_updated: Option<i64>,
}

fn json_column(row: &Row, name: &str) -> rusqlite::Result<Option<Value>> {
    let text: Option<String> = row.get(name)?;
    text.map(|t| {
        serde_json::from_str(&t).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
    })
    .transpose()
}

/// Node `decodeSessionRow`：未知的 task type 回退到 `interactive`。
fn decode(row: &Row) -> rusqlite::Result<SessionRow> {
    let nonempty = |v: Option<String>| v.filter(|s| !s.is_empty());
    let task_type: Option<String> = row.get("task_type")?;
    Ok(SessionRow {
        id: row.get("id")?,
        workspace_id: nonempty(row.get("workspace_id")?),
        parent_id: nonempty(row.get("parent_id")?),
        trace_id: nonempty(row.get("trace_id")?),
        task_type: task_type
            .filter(|t| super::codecs::TASK_TYPES.contains(&t.as_str()))
            .unwrap_or_else(|| "interactive".into()),
        directory: row.get("directory")?,
        title: row.get("title")?,
        title_source: nonempty(row.get("title_source")?),
        revert: json_column(row, "revert")?,
        permission: json_column(row, "permission")?,
        time_created: row.get("time_created")?,
        time_updated: row.get("time_updated")?,
        time_deleted: row.get("time_deleted")?,
        last_outcome: nonempty(row.get("last_outcome")?),
        // Fork: the column comes from Node's fork migration; a database without it has normal sessions only.
        incognito: match row.as_ref().column_index("fork_incognito") {
            Ok(index) => stored_incognito(row.get_ref(index)?),
            Err(_) => None,
        },
    })
}

/// Fork: whether `session` has the `fork_incognito` column (Node's `9001_fork_session_incognito`). Storage
/// preparation runs it before the desktop starts `zcode-rs`; a standalone run may open a database without it.
pub fn has_incognito_column(conn: &Connection) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "select count(*) from pragma_table_info('session') where name = 'fork_incognito'",
    )?
    .query_row([], |row| row.get::<_, i64>(0))
    .map(|count| count > 0)
}

/// Fork: the stored incognito profile of `id`; None for a normal session or a database without the column.
pub fn incognito(conn: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
    if !has_incognito_column(conn)? {
        return Ok(None);
    }
    conn.prepare_cached("select fork_incognito from session where id = ?")?
        .query_row([id], |row| row.get_ref(0).map(stored_incognito))
        .optional()
        .map(Option::flatten)
}

/// Fork: write `profile` (Node's JSON) into `fork_incognito` while it is NULL; the stored text afterwards (the
/// written one, or the one an earlier write left). `None` when the row does not exist.
pub fn freeze_incognito(
    conn: &Connection,
    id: &str,
    profile: &str,
) -> rusqlite::Result<Option<Option<String>>> {
    conn.prepare_cached(
        "update session set fork_incognito = ?2 where id = ?1 and fork_incognito is null",
    )?
    .execute([id, profile])?;
    conn.prepare_cached("select fork_incognito from session where id = ?")?
        .query_row([id], |row| row.get_ref(0).map(stored_incognito))
        .optional()
}

/// Fork: `fork_incognito` as text. A value that is not text (a BLOB, a number) is still present, so it reads as an
/// unparseable profile, i.e. lockdown (Node `parseStoredIncognitoProfile`), instead of failing the whole row.
pub fn stored_incognito(value: rusqlite::types::ValueRef<'_>) -> Option<String> {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => None,
        ValueRef::Text(text) => Some(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Integer(_) | ValueRef::Real(_) | ValueRef::Blob(_) => Some(String::new()),
    }
}

pub fn get(conn: &Connection, id: &str) -> rusqlite::Result<Option<SessionRow>> {
    conn.prepare_cached("select * from session where id = ?")?
        .query_row([id], decode)
        .optional()
}

/// Node `createSession`（upsert，保留首次的 trace 与 time_created）。
///
/// Fork: with `incognito` the insert also writes `fork_incognito` and a conflict keeps the stored value (Node
/// `coalesce(session.fork_incognito, excluded.fork_incognito)`), so the profile is set once. Without it the statement
/// does not name the column, so a database without the fork migration still creates normal sessions; an incognito
/// create there fails instead of writing a normal row.
pub fn create(conn: &Connection, input: &Create, now: i64) -> rusqlite::Result<()> {
    let created = input.time_created.unwrap_or(now);
    let updated = created;
    let titled = input.title_source.as_deref().is_some_and(|s| !s.is_empty());
    let (column, value, keep) = match input.incognito {
        Some(_) => (
            "fork_incognito,\n        ",
            "?, ",
            "fork_incognito = coalesce(session.fork_incognito, excluded.fork_incognito),\n        ",
        ),
        None => ("", "", ""),
    };
    let sql = format!(
        "insert into session (
        id, project_id, workspace_id, parent_id, trace_id, task_type, slug, directory, path,
        {column}title, title_source, title_message_id, version,
        share_url, summary_additions, summary_deletions, summary_files, summary_diffs,
        revert, permission, time_created, time_updated, time_title_updated,
        time_compacting
      ) values (?, ?, ?, ?, ?, ?, ?, ?, ?, {value}?, ?, ?, ?, ?, null, null, null, null, null, ?, ?, ?, ?, null)
      on conflict(id) do update set
        project_id = excluded.project_id,
        workspace_id = excluded.workspace_id,
        parent_id = excluded.parent_id,
        trace_id = coalesce(session.trace_id, excluded.trace_id),
        task_type = excluded.task_type,
        slug = excluded.slug,
        directory = excluded.directory,
        path = excluded.path,
        {keep}title = excluded.title,
        title_source = excluded.title_source,
        title_message_id = excluded.title_message_id,
        version = excluded.version,
        share_url = excluded.share_url,
        permission = coalesce(excluded.permission, session.permission),
        time_title_updated = excluded.time_title_updated,
        time_updated = excluded.time_updated"
    );
    let task_type = input.task_type.as_deref().unwrap_or("interactive");
    let title_source = input.title_source.as_deref().unwrap_or("first_input");
    let none = Option::<String>::None;
    let permission = input.permission.as_ref().and_then(encode);
    let title_updated = titled.then_some(updated);
    let mut values: Vec<&dyn rusqlite::ToSql> = vec![
        &input.id,
        &input.project_id,
        &input.workspace_id,
        &input.parent_id,
        &input.trace_id,
        &task_type,
        &input.slug,
        &input.directory,
        &input.path,
    ];
    if let Some(incognito) = &input.incognito {
        values.push(incognito);
    }
    values.extend::<[&dyn rusqlite::ToSql; 9]>([
        &input.title,
        &title_source,
        &none,
        &input.version,
        &none,
        &permission,
        &created,
        &updated,
        &title_updated,
    ]);
    conn.prepare_cached(&sql)?.execute(values.as_slice())?;
    Ok(())
}

/// Node `updateSession`：只更新本次输入拥有的列；标题编辑不推进活动时间。给出
/// `expected_title_sources` 时按当前标题来源做 CAS。返回改动的行数。
pub fn update(conn: &Connection, input: &Update, now: i64) -> rusqlite::Result<usize> {
    let mut fields = Vec::<String>::new();
    let mut values = Vec::<Sql>::new();
    let mut set = |name: &str, value: Option<Sql>| {
        if let Some(value) = value {
            fields.push(format!("{name} = ?"));
            values.push(value);
        }
    };
    let json = |v: &Value| encode(v).map_or(Sql::Null, Sql::Text);
    set("title", input.title.clone().map(Sql::Text));
    set("title_source", input.title_source.clone().map(Sql::Text));
    set(
        "title_message_id",
        input.title_message_id.clone().map(Sql::Text),
    );
    set("last_outcome", input.last_outcome.clone().map(Sql::Text));
    set("revert", input.revert.as_ref().map(json));
    set("permission", input.permission.as_ref().map(json));
    if input.title.is_some() || input.title_source.is_some() {
        set("time_title_updated", Some(now.into()));
    }
    if let Some(at) = input.time_updated {
        fields.push("time_updated = max(time_updated, ?)".into());
        values.push(at.into());
    }
    if fields.is_empty() {
        return Ok(0);
    }
    values.push(input.id.clone().into());
    let guard = if input.title.is_some() && !input.expected_title_sources.is_empty() {
        values.extend(input.expected_title_sources.iter().cloned().map(Sql::Text));
        format!(
            " and coalesce(title_source, 'first_input') in ({})",
            vec!["?"; input.expected_title_sources.len()].join(",")
        )
    } else {
        String::new()
    };
    conn.prepare_cached(&format!(
        "update session set {} where id=?{guard}",
        fields.join(",")
    ))?
    .execute(rusqlite::params_from_iter(values))
}

/// Fork: Node `listSessions`'s purge clause.
const NOT_PURGING: &str = "not exists(select 1 from session_purge where session_id=session.id)";

/// `/resume` 与 `-c` 的会话列表：本目录的顶层会话加 fork 出的会话（`task_type = 'fork'`），排序同
/// Node `listSessions`（`order by time_updated desc, id desc`）。
///
/// fork 也作为普通会话列出；Node `listZCodeSessions`（`roots: true`）不列 fork，而 Node 的条件只能
/// 并列（`roots` 与 `taskTypes` 是“且”），所以这条查询是本工程的。子代理子会话（`subagent_child`）与
/// App 的 selection side chat 有 `parent_id` 又不是 fork，不列（docs/specs/rust-cli/session-lifecycle.md
/// §6.2）。
pub fn list(
    conn: &Connection,
    directory: &str,
    limit: Option<i64>,
) -> rusqlite::Result<Vec<SessionRow>> {
    let mut clauses: Vec<&str> = vec!["time_deleted is null"];
    // Fork: Node `listSessions` hides a session whose purge started (0025's `session_purge`, when it exists).
    if crate::presence::has_purge_table(conn)? {
        clauses.push(NOT_PURGING);
    }
    let mut values: Vec<Sql> = vec![];
    if !directory.is_empty() {
        clauses.push("directory = ?");
        values.push(Sql::Text(directory.to_owned()));
    }
    clauses.push("(parent_id is null or task_type = 'fork')");
    let limit = limit.filter(|l| *l > 0);
    if let Some(limit) = limit {
        values.push(Sql::Integer(limit));
    }
    let sql = format!(
        "select * from session where {} order by time_updated desc, id desc{}",
        clauses.join(" and "),
        if limit.is_some() { " limit ?" } else { "" }
    );
    conn.prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(values), decode)?
        .collect()
}

/// ← 项目页与 `/resume` 页的会话（修复线 F29，docs/specs/rust-cli/node-store.md §5.1）：App 任务列表的口径
/// （Node `sessions-index` 的 `listSessions{directory, taskTypes: TASK_LIST_SESSION_TYPES, workspaceID: null}`），
/// `directory` 为 None 时不限目录（所有项目）。`created` 为真时按创建时间排。
pub fn query(
    conn: &Connection,
    directory: Option<&str>,
    created: bool,
    limit: Option<i64>,
) -> rusqlite::Result<Vec<SessionRow>> {
    let mut clauses: Vec<&str> = vec![
        "time_deleted is null",
        "workspace_id is null",
        "task_type in ('interactive', 'fork', 'workflow_parent')",
    ];
    // Fork: as `list`.
    if crate::presence::has_purge_table(conn)? {
        clauses.push(NOT_PURGING);
    }
    let mut values: Vec<Sql> = vec![];
    if let Some(directory) = directory {
        clauses.push("directory = ?");
        values.push(Sql::Text(directory.to_owned()));
    }
    if let Some(limit) = limit {
        values.push(Sql::Integer(limit));
    }
    let order = if created {
        "time_created"
    } else {
        "time_updated"
    };
    let sql = format!(
        "select * from session where {} order by {order} desc, id desc{}",
        clauses.join(" and "),
        if limit.is_some() { " limit ?" } else { "" }
    );
    conn.prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(values), decode)?
        .collect()
}

/// Node `softDeleteSession`：幂等，保留 message / part 与活动时间。
pub fn soft_delete(conn: &Connection, id: &str, time_deleted: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "update session set time_deleted = coalesce(time_deleted, ?) where id = ?",
    )?
    .execute(params![time_deleted, id])?;
    Ok(())
}

/// Node `touchSession`。
pub fn touch(conn: &Connection, id: &str, time_updated: i64) -> rusqlite::Result<()> {
    conn.prepare_cached("update session set time_updated = max(time_updated, ?) where id = ?")?
        .execute(params![time_updated, id])?;
    Ok(())
}

/// 新会话行要从原会话行取的列（Node `buildForkedSessionInput`）。
pub struct ForkParent {
    pub project_id: String,
    pub workspace_id: Option<String>,
    pub trace_id: Option<String>,
    pub slug: String,
    pub directory: String,
    pub path: Option<String>,
    pub title: String,
    pub version: String,
    pub permission: Option<Value>,
    pub revert: Option<Value>,
}

/// 分叉时新会话行要从原会话行取的列；原会话不在或已删时 None。
pub fn fork_parent(conn: &Connection, id: &str) -> rusqlite::Result<Option<ForkParent>> {
    let json = |text: Option<String>| text.and_then(|text| serde_json::from_str(&text).ok());
    conn.query_row(
        "select project_id, workspace_id, trace_id, slug, directory, path, title, version,
           permission, revert
         from session where id = ? and time_deleted is null",
        [id],
        |row| {
            Ok(ForkParent {
                project_id: row.get(0)?,
                workspace_id: row.get::<_, Option<String>>(1)?.filter(|s| !s.is_empty()),
                trace_id: row.get::<_, Option<String>>(2)?.filter(|s| !s.is_empty()),
                slug: row.get(3)?,
                directory: row.get(4)?,
                path: row.get(5)?,
                title: row.get(6)?,
                version: row.get(7)?,
                permission: json(row.get(8)?),
                revert: json(row.get(9)?),
            })
        },
    )
    .optional()
}

/// 会话所属的项目（`session.project_id`）。
pub fn project_id(conn: &Connection, id: &str) -> rusqlite::Result<String> {
    conn.prepare_cached("select project_id from session where id = ?")?
        .query_row(params![id], |row| row.get(0))
}

/// 会话的目标（Node `session_target`）：分叉时复制的列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub target_id: String,
    pub objective: String,
    pub summary_title: Option<String>,
    pub status: String,
    pub token_budget: Option<i64>,
    pub tokens_used: i64,
    pub time_used_seconds: i64,
    pub time_created: i64,
    pub time_updated: i64,
}

/// 这个会话的目标；没有时 None。
pub fn target(conn: &Connection, session: &str) -> rusqlite::Result<Option<Target>> {
    conn.query_row(
        "select target_id, objective, summary_title, status, token_budget, tokens_used,
               time_used_seconds, time_created, time_updated
             from session_target where session_id = ?",
        [session],
        |row| {
            Ok(Target {
                target_id: row.get(0)?,
                objective: row.get(1)?,
                summary_title: row.get(2)?,
                status: row.get(3)?,
                token_budget: row.get(4)?,
                tokens_used: row.get(5)?,
                time_used_seconds: row.get(6)?,
                time_created: row.get(7)?,
                time_updated: row.get(8)?,
            })
        },
    )
    .optional()
}

/// Node `cloneSessionTargetForFork` 写的一行（没有正在跑的输入）。
pub fn insert_target(conn: &Connection, session: &str, target: &Target) -> rusqlite::Result<()> {
    conn.execute(
        "insert into session_target (
               session_id, target_id, objective, summary_title, status, token_budget, tokens_used,
               time_used_seconds, active_input_id, active_run_started_at, active_run_last_seen_at,
               time_created, time_updated
             ) values (?, ?, ?, ?, ?, ?, ?, ?, null, null, null, ?, ?)",
        params![
            session,
            target.target_id,
            target.objective,
            target.summary_title,
            target.status,
            target.token_budget,
            target.tokens_used,
            target.time_used_seconds,
            target.time_created,
            target.time_updated
        ],
    )?;
    Ok(())
}

/// Fork (desktop App): the goal row as Node writes it (`setSessionTarget`, `startSessionTargetRun`,
/// `updateSessionTargetSummaryTitle`, `finishSessionTargetRun`): one upsert. A new target id resets the creation time;
/// tokens and the budget are left as stored (this kernel does not account them).
pub struct SavedTarget<'a> {
    pub target_id: &'a str,
    pub objective: &'a str,
    pub summary_title: Option<&'a str>,
    pub status: &'a str,
    pub time_used_seconds: i64,
    /// The running stretch's start and the write time; both NULL when no stretch runs.
    pub active_run: Option<(i64, i64)>,
    pub now: i64,
}

pub fn save_target(
    conn: &Connection,
    session: &str,
    target: &SavedTarget<'_>,
) -> rusqlite::Result<()> {
    let (started, seen) = target.active_run.unzip();
    conn.prepare_cached(
        "insert into session_target (
               session_id, target_id, objective, summary_title, status, token_budget, tokens_used,
               time_used_seconds, active_input_id, active_run_started_at, active_run_last_seen_at,
               time_created, time_updated
             ) values (?1, ?2, ?3, ?4, ?5, null, 0, ?6, ?7, ?8, ?9, ?10, ?10)
             on conflict(session_id) do update set
               time_created = case when session_target.target_id = excluded.target_id
                 then session_target.time_created else excluded.time_created end,
               tokens_used = case when session_target.target_id = excluded.target_id
                 then session_target.tokens_used else 0 end,
               token_budget = case when session_target.target_id = excluded.target_id
                 then session_target.token_budget else null end,
               target_id = excluded.target_id,
               objective = excluded.objective,
               summary_title = excluded.summary_title,
               status = excluded.status,
               time_used_seconds = excluded.time_used_seconds,
               active_input_id = excluded.active_input_id,
               active_run_started_at = excluded.active_run_started_at,
               active_run_last_seen_at = excluded.active_run_last_seen_at,
               time_updated = max(session_target.time_updated, excluded.time_updated)",
    )?
    .execute(params![
        session,
        target.target_id,
        target.objective,
        target.summary_title,
        target.status,
        target.time_used_seconds,
        started.map(|_| target.target_id),
        started,
        seen,
        target.now
    ])?;
    Ok(())
}

/// Node `clearSessionTarget`.
pub fn clear_target(conn: &Connection, session: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("delete from session_target where session_id = ?")?
        .execute([session])?;
    Ok(())
}

/// The goal row with its running stretch (`active_run_started_at`, `active_run_last_seen_at`).
pub struct StoredTarget {
    pub target: Target,
    pub active_run: Option<(i64, Option<i64>)>,
}

pub fn stored_target(conn: &Connection, session: &str) -> rusqlite::Result<Option<StoredTarget>> {
    let Some(target) = target(conn, session)? else {
        return Ok(None);
    };
    let (started, seen): (Option<i64>, Option<i64>) = conn.query_row(
        "select active_run_started_at, active_run_last_seen_at from session_target where session_id = ?",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(Some(StoredTarget {
        target,
        active_run: started.map(|started| (started, seen)),
    }))
}
