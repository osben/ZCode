//! The project memory port of the desktop app-server (specs/fork-rust-project-memory.md, slice 2): which sessions get a root,
//! which root, and what the Host's frozen values and the override file add.

#![allow(
    clippy::disallowed_methods,
    reason = "test: prepares and inspects a temporary directory with the standard library"
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
use rust_cli_kernel_api::ids::{EnvironmentId, SessionId};
use rust_cli_kernel_api::model::{ModelSelection, QuerySource};
use rust_cli_kernel_api::orchestration::ContextRequest;
use rust_cli_kernel_api::permission::PermissionMode;
use rust_cli_kernel_api::project_memory::{
    HostMemory, MemoryRoots, ProjectMemoryGates, ProjectMemorySource,
};
use rust_cli_kernel_api::store::{SessionWorkspace, StoreError};

use super::{ProjectRoots, SessionWorkspaces, cli_storage_root};

struct Host(HostMemory);

#[async_trait]
impl ProjectMemorySource for Host {
    async fn read(&self, _session: &SessionId) -> Result<HostMemory, String> {
        Ok(self.0)
    }
}

struct Rows {
    workspace: Option<SessionWorkspace>,
    asked: AtomicUsize,
}

#[async_trait]
impl SessionWorkspaces for Rows {
    async fn workspace(
        &self,
        _session: &SessionId,
    ) -> Result<Option<SessionWorkspace>, StoreError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(self.workspace.clone())
    }
}

fn row(directory: &str, identity: Option<&str>) -> Option<SessionWorkspace> {
    Some(SessionWorkspace {
        directory: directory.to_owned(),
        identity: identity.map(str::to_owned),
    })
}

struct Fixture {
    roots: ProjectRoots,
    gates: Arc<ProjectMemoryGates>,
    storage: tempfile::TempDir,
    home: tempfile::TempDir,
}

fn session() -> SessionId {
    SessionId::new("s")
}

async fn fixture(host: HostMemory, workspace: Option<SessionWorkspace>) -> Fixture {
    let gates = Arc::new(ProjectMemoryGates::new(Arc::new(Host(host))));
    gates.open(&session());
    gates.ensure(&session()).await.unwrap();
    let storage = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let roots = ProjectRoots {
        gates: gates.clone(),
        workspaces: Arc::new(Rows {
            workspace,
            asked: AtomicUsize::new(0),
        }),
        enabled: true,
        cli_root: Some(storage.path().join("cli")),
        home: Some(home.path().to_path_buf()),
    };
    Fixture {
        roots,
        gates,
        storage,
        home,
    }
}

const ON: HostMemory = HostMemory {
    enabled: true,
    index_as_context: false,
};

fn request(session: &SessionId, source: QuerySource) -> ContextRequest {
    ContextRequest::new(
        session.clone(),
        WorkspaceRef {
            environment: EnvironmentId::new("local"),
            root: EnvPath::new("/execution/worktree"),
        },
        source,
        PermissionMode::Default,
        ModelSelection::new("p".to_owned(), rust_cli_base::models::GLM_5_3.to_owned()),
    )
}

#[tokio::test]
async fn an_open_gate_gives_nodes_root_of_the_listed_workspace_and_creates_it() {
    let run = fixture(ON, row("/Users/dev/My Project", None)).await;
    let memory = run
        .roots
        .project(&request(&session(), QuerySource::MainThread))
        .await
        .unwrap();
    let expected = rust_cli_memory::ProjectMemoryRoot::resolve(
        &run.storage.path().join("cli"),
        None,
        "/Users/dev/My Project",
        cfg!(windows),
    );
    assert_eq!(memory.root, expected.dir());
    assert!(memory.root.ends_with("memory"));
    assert!(memory.root.is_dir());
    assert!(!memory.index_as_context);
    assert_eq!(memory.guidance, None);
}

/// Never the directory the session runs in: an execution worktree must not move the root.
#[tokio::test]
async fn the_execution_worktree_does_not_move_the_root() {
    let plain = fixture(ON, row("/Users/dev/My Project", None)).await;
    let mut worktree_request = request(&session(), QuerySource::MainThread);
    worktree_request.workspace.root = EnvPath::new("/Users/dev/My Project/.zcode/worktrees/a");
    let moved = plain.roots.project(&worktree_request).await.unwrap();
    let same = plain
        .roots
        .project(&request(&session(), QuerySource::MainThread))
        .await
        .unwrap();
    assert_eq!(moved.root, same.root);
}

#[tokio::test]
async fn a_workspace_identity_replaces_the_path_as_the_key() {
    let run = fixture(ON, row("/Users/dev/repo", Some("  id-1  "))).await;
    let memory = run
        .roots
        .project(&request(&session(), QuerySource::MainThread))
        .await
        .unwrap();
    let expected = rust_cli_memory::ProjectMemoryRoot::resolve(
        &run.storage.path().join("cli"),
        Some("id-1"),
        "/Users/dev/repo",
        false,
    );
    assert_eq!(memory.root, expected.dir());
    assert!(memory.root.to_string_lossy().contains("project-"));
}

#[tokio::test]
async fn the_hosts_index_as_context_flag_and_the_guidance_override_ride_along() {
    let run = fixture(
        HostMemory {
            enabled: true,
            index_as_context: true,
        },
        row("/w", None),
    )
    .await;
    let directory = run.home.path().join(".zcode/system-prompt");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("memory-guidance.md"),
        "\n custom {{memoryRoot}} \n",
    )
    .unwrap();
    let memory = run
        .roots
        .project(&request(&session(), QuerySource::MainThread))
        .await
        .unwrap();
    assert!(memory.index_as_context);
    assert_eq!(memory.guidance.as_deref(), Some("custom {{memoryRoot}}"));
}

#[tokio::test]
async fn a_closed_gate_gives_no_root_and_creates_no_directory() {
    type Close = Box<dyn Fn(&mut ProjectRoots)>;
    let closed: [(&str, Close); 4] = [
        ("config", Box::new(|roots| roots.enabled = false)),
        ("storage", Box::new(|roots| roots.cli_root = None)),
        (
            "row",
            Box::new(|roots| {
                roots.workspaces = Arc::new(Rows {
                    workspace: None,
                    asked: AtomicUsize::new(0),
                });
            }),
        ),
        (
            "unregistered",
            Box::new(|roots| {
                roots.gates = Arc::new(ProjectMemoryGates::new(Arc::new(Host(ON))));
            }),
        ),
    ];
    for (name, close) in closed {
        let mut run = fixture(ON, row("/w", None)).await;
        close(&mut run.roots);
        let memory = run
            .roots
            .project(&request(&session(), QuerySource::MainThread))
            .await;
        assert!(memory.is_none(), "{name}");
        assert!(!run.storage.path().join("cli").exists(), "{name}");
    }
}

#[tokio::test]
async fn the_host_switch_off_or_not_yet_known_gives_no_root() {
    let off = fixture(
        HostMemory {
            enabled: false,
            index_as_context: false,
        },
        row("/w", None),
    )
    .await;
    assert!(
        off.roots
            .project(&request(&session(), QuerySource::MainThread))
            .await
            .is_none()
    );
    // Opened, but the Host's answer is not in yet.
    let unread = fixture(ON, row("/w", None)).await;
    let fresh = SessionId::new("fresh");
    unread.gates.open(&fresh);
    assert!(
        unread
            .roots
            .project(&request(&fresh, QuerySource::MainThread))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn only_a_main_equivalent_request_gets_a_root() {
    let run = fixture(ON, row("/w", None)).await;
    let sources = [
        (QuerySource::MainThread, true),
        (QuerySource::Compact, true),
        (QuerySource::Subagent("Explore".to_owned()), false),
    ];
    for (source, expected) in sources {
        let got = run
            .roots
            .project(&request(&session(), source.clone()))
            .await;
        assert_eq!(got.is_some(), expected, "{source:?}");
    }
    // A child session of an agent: its own id answers to the root session, and it is not a root.
    run.gates.set_roots(Arc::new(|id: &SessionId| {
        if id.as_str() == "child" {
            SessionId::new("s")
        } else {
            id.clone()
        }
    }));
    assert!(
        run.roots
            .project(&request(&SessionId::new("child"), QuerySource::MainThread))
            .await
            .is_none()
    );
    // A compaction request of a subagent keeps the agent id.
    let mut compact = request(&session(), QuerySource::Compact);
    compact.agent = Some(rust_cli_kernel_api::ids::AgentId::new("a1"));
    assert!(run.roots.project(&compact).await.is_none());
}

/// Node `getCliStorageRoot`: a storage root whose last segment is `cli` is used as it is.
#[test]
fn the_cli_storage_root_is_not_nested_twice() {
    assert_eq!(cli_storage_root(Path::new("/s")), PathBuf::from("/s/cli"));
    assert_eq!(
        cli_storage_root(Path::new("/s/cli")),
        PathBuf::from("/s/cli")
    );
    assert_eq!(
        cli_storage_root(Path::new("/s/cli/")),
        PathBuf::from("/s/cli")
    );
}

/// Node falls back to `os.homedir()` when neither variable is set.
#[cfg(unix)]
#[test]
fn the_override_home_falls_back_to_the_system_home() {
    let empty: rust_cli_base::secret::EnvSnapshot = Vec::<(String, String)>::new().into();
    assert!(super::overrides_home(&empty).is_some());
}

/// Fork (slice 3): the write boundary asks for the root the prompt names, from the same gate, and for no other session.
#[tokio::test]
async fn the_write_boundary_gets_the_prompts_root_only_where_the_gate_is_open() {
    use rust_cli_kernel_api::memory_files::MemoryFileRoots;
    let run = fixture(ON, row("/Users/dev/My Project", None)).await;
    let memory = run
        .roots
        .project(&request(&session(), QuerySource::MainThread))
        .await
        .unwrap();
    let roots = super::ProjectFileRoots(Arc::new(run.roots));
    assert_eq!(
        roots.root(&session()).await.as_deref(),
        memory.root.to_str()
    );
    // A fork and a side chat are their own root once the Host's table holds them; a session no open registered, and a
    // subagent child (its root is its parent's), get none.
    assert_eq!(roots.root(&SessionId::new("unregistered")).await, None);
    run.gates.inherit(&session(), &SessionId::new("fork"));
    assert!(roots.root(&SessionId::new("fork")).await.is_some());
    assert_eq!(roots.root(&SessionId::new("sess_subagent_x")).await, None);
}

#[tokio::test]
async fn a_closed_gate_gives_the_write_boundary_no_root() {
    use rust_cli_kernel_api::memory_files::MemoryFileRoots;
    for (host, enabled) in [(HostMemory::default(), true), (ON, false)] {
        let mut run = fixture(host, row("/Users/dev/My Project", None)).await;
        run.roots.enabled = enabled;
        let roots = super::ProjectFileRoots(Arc::new(run.roots));
        assert_eq!(roots.root(&session()).await, None);
    }
    // A session whose row cannot be read has none either.
    let run = fixture(ON, None).await;
    let roots = super::ProjectFileRoots(Arc::new(run.roots));
    assert_eq!(roots.root(&session()).await, None);
}

#[test]
fn the_override_home_follows_nodes_order() {
    use rust_cli_base::secret::EnvSnapshot;
    let snapshot = |pairs: &[(&str, &str)]| -> EnvSnapshot {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let home = |pairs: &[(&str, &str)]| super::overrides_home(&snapshot(pairs));
    assert_eq!(
        home(&[("HOME", " /h "), ("USERPROFILE", "C:\\u")]),
        Some(PathBuf::from("/h"))
    );
    assert_eq!(
        home(&[("HOME", "  "), ("USERPROFILE", "C:\\u")]),
        Some(PathBuf::from("C:\\u"))
    );
}
