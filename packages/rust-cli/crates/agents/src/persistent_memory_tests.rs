//! Fork (rule 18, specs/fork-rust-subagent-runtime-config.md): a subagent's persistent memory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::project_memory::{HostMemory, ProjectMemoryGates, ProjectMemorySource};
use rust_cli_kernel_api::subagent_config::AgentMemoryScope;

use super::{project_memory_tools, prompt, root, sanitize_key};
use crate::definitions::builtins;

#[test]
fn the_scope_names_are_user_project_and_local() {
    assert_eq!(
        AgentMemoryScope::from_name("user"),
        Some(AgentMemoryScope::User)
    );
    assert_eq!(
        AgentMemoryScope::from_name("project"),
        Some(AgentMemoryScope::Project)
    );
    assert_eq!(
        AgentMemoryScope::from_name("local"),
        Some(AgentMemoryScope::Local)
    );
    assert_eq!(AgentMemoryScope::from_name("global"), None);
}

#[test]
fn the_key_keeps_word_characters_and_replaces_the_rest() {
    assert_eq!(sanitize_key("code reviewer!"), "code-reviewer-");
    assert_eq!(sanitize_key("docs_writer-2"), "docs_writer-2");
    assert_eq!(sanitize_key(""), "unknown");
}

#[test]
fn each_scope_has_its_own_root() {
    let storage = Path::new("/store");
    let workspace = Path::new("/work");
    assert_eq!(
        root(AgentMemoryScope::User, storage, workspace, "rev"),
        PathBuf::from("/store/agent-memory/rev")
    );
    assert_eq!(
        root(AgentMemoryScope::Project, storage, workspace, "rev"),
        PathBuf::from("/work/.zcode/agent-memory/rev")
    );
    assert_eq!(
        root(AgentMemoryScope::Local, storage, workspace, "rev"),
        PathBuf::from("/work/.zcode/agent-memory-local/rev")
    );
}

#[test]
fn the_prompt_names_the_root_the_scope_and_the_index() {
    let text = prompt(
        "- [Style](style.md) — terse",
        Path::new("/work/.zcode/agent-memory/rev"),
        AgentMemoryScope::Project,
    );
    assert!(text.starts_with("# Persistent Agent Memory\n"), "{text}");
    assert!(
        text.contains("persistent, file-based memory system at `/work/.zcode/agent-memory/rev/`"),
        "{text}"
    );
    assert!(
        text.contains("- Since this memory is project-scope and shared with your team via version control, tailor your memories to this project"),
        "{text}"
    );
    assert!(!text.contains("<SCOPE_GUIDANCE>"), "{text}");
    assert!(
        text.ends_with("## MEMORY.md\n\n- [Style](style.md) — terse"),
        "{text}"
    );
}

#[test]
fn an_empty_index_says_so() {
    let text = prompt("  ", Path::new("/s"), AgentMemoryScope::User);
    assert!(
        text.ends_with("## MEMORY.md\n\nYour MEMORY.md is currently empty. When you save new memories, they will appear here."),
        "{text}"
    );
}

#[test]
fn a_memory_child_with_a_tool_list_gets_write_and_edit_once() {
    let mut definition = builtins().remove(0);
    definition.tools = Some(vec!["Read".to_owned(), "Write".to_owned()]);
    definition.memory = Some(AgentMemoryScope::User);
    project_memory_tools(&mut definition);
    assert_eq!(
        definition.tools,
        Some(vec![
            "Read".to_owned(),
            "Write".to_owned(),
            "Edit".to_owned()
        ])
    );
}

#[test]
fn a_child_without_memory_or_without_a_tool_list_keeps_its_tools() {
    let mut plain = builtins().remove(0);
    plain.tools = Some(vec!["Read".to_owned()]);
    project_memory_tools(&mut plain);
    assert_eq!(plain.tools, Some(vec!["Read".to_owned()]));

    let mut inherit = builtins().remove(0);
    inherit.tools = None;
    inherit.memory = Some(AgentMemoryScope::Local);
    let wildcard_tools = Some(vec!["*".to_owned()]);
    let mut wildcard = inherit.clone();
    wildcard.tools = wildcard_tools.clone();
    project_memory_tools(&mut wildcard);
    assert_eq!(wildcard.tools, wildcard_tools);
    project_memory_tools(&mut inherit);
    assert_eq!(inherit.tools, None);
}

#[test]
fn the_storage_root_is_configured_only_when_memory_is_enabled_and_used() {
    let storage = Path::new("/store");
    assert_eq!(
        super::configured_root(true, true, Some(storage)),
        Some(PathBuf::from("/store"))
    );
    assert_eq!(super::configured_root(false, true, Some(storage)), None);
    assert_eq!(super::configured_root(true, false, Some(storage)), None);
    assert_eq!(super::configured_root(true, true, None), None);
}

struct HostSwitch(bool);

#[async_trait::async_trait]
impl ProjectMemorySource for HostSwitch {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        Ok(HostMemory {
            enabled: self.0,
            index_as_context: false,
        })
    }
}

struct HostDown;

#[async_trait::async_trait]
impl ProjectMemorySource for HostDown {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        Err("the host is gone".to_owned())
    }
}

fn gates(source: impl ProjectMemorySource + 'static) -> Arc<ProjectMemoryGates> {
    let gates = ProjectMemoryGates::new(Arc::new(source));
    gates.open(&SessionId::new("root"));
    gates.set_roots(Arc::new(|session: &SessionId| {
        if session.as_str().starts_with("sess_subagent_") {
            SessionId::new("root")
        } else {
            session.clone()
        }
    }));
    Arc::new(gates)
}

/// specs/fork-rust-project-memory.md slice 1 (Node `loadPersistentAgentMemory`'s `memory.enabled`): a child's own memory
/// root needs the root session's Host switch on, besides `features.memory`, `memory.use`, the incognito profile and a
/// storage root. Without a Host (the TUI and `-p`) there is no Host switch.
#[tokio::test]
async fn a_child_memory_root_follows_the_hosts_switch() {
    let storage = Path::new("/store");
    let child = SessionId::new("sess_subagent_a1");
    let on = gates(HostSwitch(true));
    assert_eq!(
        super::child_root(Some(&on), false, &child, Some(storage)).await,
        Some(storage)
    );
    let off = gates(HostSwitch(false));
    assert_eq!(
        super::child_root(Some(&off), false, &child, Some(storage)).await,
        None,
        "the switch is off"
    );
    assert_eq!(
        super::child_root(None, false, &child, Some(storage)).await,
        Some(storage),
        "no Host, no switch"
    );
    assert_eq!(
        super::child_root(Some(&on), true, &child, Some(storage)).await,
        None,
        "incognito without memory"
    );
    assert_eq!(
        super::child_root(Some(&on), false, &child, None).await,
        None,
        "no storage root"
    );
}

/// The child reads its root's value; the Host is asked once for the whole tree.
#[tokio::test]
async fn a_child_reads_the_root_sessions_switch_and_a_failed_read_is_off() {
    let storage = Path::new("/store");
    let on = gates(HostSwitch(true));
    on.ensure(&SessionId::new("root")).await.unwrap();
    on.inherit(&SessionId::new("root"), &SessionId::new("fork"));
    for session in ["root", "sess_subagent_x", "fork"] {
        assert_eq!(
            super::child_root(Some(&on), false, &SessionId::new(session), Some(storage)).await,
            Some(storage),
            "{session}"
        );
    }
    let down = gates(HostDown);
    assert_eq!(
        super::child_root(
            Some(&down),
            false,
            &SessionId::new("sess_subagent_a1"),
            Some(storage)
        )
        .await,
        None
    );
}

/// The guard forgets the root on every way a run can end: a panic, a cancelled run (its future dropped at an await), and each
/// of two children that run at the same time has its own entry.
#[tokio::test]
async fn the_guard_forgets_the_root_on_a_panic_a_cancel_and_per_child() {
    use rust_cli_kernel_api::memory_files::{MemoryFileRootTable, MemoryFileRoots};
    let table = Arc::new(MemoryFileRootTable::new());
    let (a, b) = (
        SessionId::new("sess_subagent_agent_a"),
        SessionId::new("sess_subagent_agent_b"),
    );
    let guard_a = super::register_root(Some(&table), &a, PathBuf::from("/m/a"));
    let guard_b = super::register_root(Some(&table), &b, PathBuf::from("/m/b"));
    assert_eq!(table.root(&a).await.as_deref(), Some("/m/a"));
    assert_eq!(table.root(&b).await.as_deref(), Some("/m/b"));
    drop(guard_a);
    assert_eq!(table.root(&a).await, None);
    assert_eq!(
        table.root(&b).await.as_deref(),
        Some("/m/b"),
        "the other child keeps its own"
    );
    drop(guard_b);

    let panicking = {
        let table = table.clone();
        let child = a.clone();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = super::register_root(Some(&table), &child, PathBuf::from("/m/a"));
            panic!("the run panicked");
        }))
    };
    assert!(panicking.is_err());
    assert_eq!(table.root(&a).await, None, "a panic forgets it");

    let cancelled = {
        let table = table.clone();
        let child = b.clone();
        async move {
            let _guard = super::register_root(Some(&table), &child, PathBuf::from("/m/b"));
            std::future::pending::<()>().await;
        }
    };
    let timed_out = tokio::time::timeout(std::time::Duration::from_millis(10), cancelled).await;
    assert!(timed_out.is_err());
    assert_eq!(table.root(&b).await, None, "a cancelled run forgets it");
}

/// Fork (project memory, slice 3): the child's own root is what its Write and Edit may use while it runs, never the parent's.
#[tokio::test]
async fn a_childs_root_is_registered_for_its_run_only() {
    use rust_cli_kernel_api::memory_files::{MemoryFileRootTable, MemoryFileRoots};
    let table = Arc::new(MemoryFileRootTable::new());
    let parent = SessionId::new("sess_main");
    let child = SessionId::new("sess_subagent_agent_1");
    table.set(&parent, PathBuf::from("/store/memories/projects/p/memory"));
    let own = root(
        AgentMemoryScope::Project,
        Path::new("/store"),
        Path::new("/work"),
        "code reviewer",
    );
    let guard = super::register_root(Some(&table), &child, own.clone());
    assert_eq!(
        table.root(&child).await.as_deref(),
        own.to_str(),
        "the child's own root"
    );
    assert_eq!(
        table.root(&parent).await.as_deref(),
        Some("/store/memories/projects/p/memory"),
        "the parent keeps its own"
    );
    drop(guard);
    assert_eq!(table.root(&child).await, None);
    assert!(super::register_root(None, &child, own).is_none());
}
