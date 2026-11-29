//! Node's project memory root (specs/fork-rust-project-memory.md section 1.2): `<cli storage>/memories/projects/
//! <slug>-<hash16>/memory`, derived exactly as `core/src/memory/project-root.ts` does. A pure function of the storage
//! root and the session's workspace key; it does no IO.

use std::path::{Component, Path, PathBuf};

/// The slug cut of Node's `sanitizeProjectSlug`.
const SLUG_LIMIT: usize = 48;
/// Hex characters of the sha256 kept in the key.
const HASH_LEN: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMemoryRoot {
    key: String,
    dir: PathBuf,
}

impl ProjectMemoryRoot {
    /// `identity` is the workspace identity when the session has one (a remote or otherwise keyed workspace), else the
    /// resolved absolute `workspace_path` is the key source. `lowercase_path` is Node's `process.platform === "win32"`:
    /// the path (never the identity) is lower-cased before hashing.
    pub fn resolve(
        cli_storage_root: &Path,
        identity: Option<&str>,
        workspace_path: &str,
        lowercase_path: bool,
    ) -> Self {
        let identity = identity
            .map(trim_js)
            .filter(|identity| !identity.is_empty());
        let resolved = resolve_path(workspace_path);
        let source = match identity {
            Some(identity) => identity.to_owned(),
            None if lowercase_path => resolved.to_lowercase(),
            None => resolved.clone(),
        };
        let mut hash = rust_cli_base::hash::sha256_hex(source.as_bytes());
        hash.truncate(HASH_LEN);
        let slug = if identity.is_some() {
            "project".to_owned()
        } else {
            slug(basename(&resolved))
        };
        let key = format!("{slug}-{hash}");
        let dir = cli_storage_root
            .join("memories")
            .join("projects")
            .join(&key)
            .join("memory");
        Self { key, dir }
    }

    /// The directory name under `memories/projects`.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The memory directory (it holds `MEMORY.md` and the fact files).
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// JS `String.prototype.trim`: White_Space plus U+FEFF, without U+0085 (which Rust's `trim` strips).
fn trim_js(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}')
}

/// Node `path.resolve` for one argument: absolute, with `.`, `..` and repeated or trailing separators folded.
fn resolve_path(path: &str) -> String {
    // A session's workspace key is absolute. A relative one is taken from the filesystem root: the agent process's own
    // directory is never a workspace (Node resolves it against `process.cwd()`, a known difference for input that does
    // not occur).
    let mut base = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
    base.push(path);
    let mut out = PathBuf::new();
    for part in base.components() {
        match part {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(part),
            Component::ParentDir => {
                // Above the root stays at the root.
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::CurDir => {}
        }
    }
    out.to_string_lossy().into_owned()
}

/// The last segment of a resolved path (Node `basename`; empty for the filesystem root).
fn basename(resolved: &str) -> &str {
    resolved
        .rsplit(['/', std::path::MAIN_SEPARATOR])
        .next()
        .unwrap_or_default()
}

/// Node `sanitizeProjectSlug` (the empty basename defaults to `project` first, then the cut, then the empty check).
fn slug(name: &str) -> String {
    let name = if name.is_empty() { "project" } else { name };
    let mut kept = String::new();
    let mut gap = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            if gap {
                kept.push('-');
                gap = false;
            }
            kept.push(c);
        } else {
            gap = true;
        }
    }
    if gap {
        kept.push('-');
    }
    // Only ASCII is left, so a byte cut is a UTF-16 cut.
    let trimmed = kept.trim_matches('-');
    let cut = &trimmed[..trimmed.len().min(SLUG_LIMIT)];
    if cut.is_empty() {
        "project".to_owned()
    } else {
        cut.to_owned()
    }
}

#[cfg(test)]
#[path = "project_root_tests.rs"]
mod tests;
