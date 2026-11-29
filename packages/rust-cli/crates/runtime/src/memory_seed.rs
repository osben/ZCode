//! Fork (specs/fork-rust-project-memory.md, slice 2): the announced project memory index counts as read.
//!
//! Node's context initialization writes a read state record for `MEMORY.md` (`seededFromContext`), so a Write or Edit of the
//! index needs no Read first. The read state belongs to the tools; the context assembler reaches it through this port.

use std::sync::Arc;

use rust_cli_kernel_api::env::FileVersion;
use rust_cli_kernel_api::ids::{MachineName, SessionId};
use rust_cli_kernel_api::project_memory::ReadSeed;
use rust_cli_tools::ReadFileState;
use rust_cli_tools::file_state::{Baseline, FileState};

pub(crate) struct IndexSeed(pub(crate) Arc<ReadFileState>);

impl ReadSeed for IndexSeed {
    fn seed(
        &self,
        session: &SessionId,
        path: &str,
        content: &str,
        version: FileVersion,
        partial: bool,
    ) {
        self.0.set_at(
            session,
            &MachineName::primary(),
            path,
            FileState {
                content: content.to_owned(),
                baseline: Baseline::Version(version),
                offset: None,
                limit: None,
                partial,
                not_in_context: false,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> SessionId {
        SessionId::new("s")
    }

    #[test]
    fn a_seed_is_a_read_record_of_the_primary_machine() {
        let state = Arc::new(ReadFileState::default());
        IndexSeed(state.clone()).seed(
            &session(),
            "/m/MEMORY.md",
            "- a\n",
            FileVersion::new("v1"),
            true,
        );
        let found = state
            .get_at(&session(), &MachineName::primary(), "/m/MEMORY.md")
            .unwrap();
        assert_eq!(found.content, "- a\n");
        assert_eq!(found.baseline, Baseline::Version(FileVersion::new("v1")));
        assert!(found.partial);
        assert!(!found.is_full_view());
    }

    #[test]
    fn an_unchanged_full_seed_is_a_full_view_and_replaces_an_older_record() {
        let state = Arc::new(ReadFileState::default());
        let seed = IndexSeed(state.clone());
        seed.seed(
            &session(),
            "/m/MEMORY.md",
            "- a",
            FileVersion::new("v1"),
            true,
        );
        seed.seed(
            &session(),
            "/m/MEMORY.md",
            "- b",
            FileVersion::new("v2"),
            false,
        );
        let found = state
            .get_at(&session(), &MachineName::primary(), "/m/MEMORY.md")
            .unwrap();
        assert_eq!(found.content, "- b");
        assert!(found.is_full_view() && found.is_in_context());
    }
}
