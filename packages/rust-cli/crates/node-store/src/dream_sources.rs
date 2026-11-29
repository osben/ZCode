//! Fork (specs/fork-rust-project-memory.md, slice 5): the rows a dream's session filter reads, Node's `listSessions()` of the
//! shared session index (`adapters/src/storage/session-store/repositories/sessions.ts`).

use rusqlite::Connection;
use rust_cli_kernel_api::dream::DreamSource;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::incognito::IncognitoProfile;
use rust_cli_kernel_api::store::StoreError;

use crate::repo::sessions;
use crate::{OrStorage, presence};

/// Every session that is not deleted and not being purged, whatever its task type: the filter decides which of them feed a
/// dream. A task type this build does not know reads as `interactive`, as Node's `decodeSessionRow` reads it.
pub(crate) fn dream_sources(conn: &Connection) -> Result<Vec<DreamSource>, StoreError> {
    let has_incognito = sessions::has_incognito_column(conn).storage()?;
    let purge = if presence::has_purge_table(conn).storage()? {
        " and not exists(select 1 from session_purge where session_id = session.id)"
    } else {
        ""
    };
    let incognito = if has_incognito {
        "fork_incognito"
    } else {
        "null"
    };
    let sql = format!(
        "select id, task_type, workspace_id, directory, {incognito} from session where time_deleted is null{purge} \
         order by time_updated desc, id desc"
    );
    let mut statement = conn.prepare_cached(&sql).storage()?;
    let rows = statement
        .query_map([], |row| {
            let task_type: Option<String> = row.get(1)?;
            let workspace_id: Option<String> = row.get(2)?;
            let stored = row.get_ref(4)?;
            Ok(DreamSource {
                id: SessionId::new(row.get::<_, String>(0)?),
                task_type: Some(
                    task_type
                        .filter(|task| crate::repo::codecs::TASK_TYPES.contains(&task.as_str()))
                        .unwrap_or_else(|| "interactive".to_owned()),
                ),
                workspace_id: workspace_id.filter(|id| !id.is_empty()),
                directory: row.get(3)?,
                incognito: sessions::stored_incognito(stored)
                    .map(|text| IncognitoProfile::from_stored(&text)),
            })
        })
        .storage()?;
    rows.collect::<Result<Vec<_>, _>>().storage()
}

#[cfg(test)]
#[path = "dream_sources_tests.rs"]
mod tests;
