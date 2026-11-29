//! Fork (slice 4): Node's `scanMemoryManifest` (`core/src/memory/recall/manifest.ts`), the list the extraction prompt shows.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use yaml_rust2::{Yaml, YamlLoader};

use crate::extraction_prompt::ManifestEntry;

const FILE_LIMIT: usize = 200;
const PREVIEW_LINES: usize = 30;
/// How much of a file is read for its first 30 lines.
const PREVIEW_BYTES: u64 = 64 * 1024;
const JOURNAL_DIRECTORY: &str = ".fork_dream-journal";
const TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];

/// Node `scanMemoryManifest`: every `.md` file below `root` except `MEMORY.md`, the Dream journal directory skipped, newest first,
/// at most 200. Any failure to list a directory gives an empty list, as Node's catch does; a file that cannot be read is left out.
pub async fn scan_manifest(root: &Path) -> Vec<ManifestEntry> {
    let Ok(paths) = collect(root).await else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for path in paths {
        if let Some(entry) = read_entry(root, &path).await {
            entries.push(entry);
        }
    }
    // Stable, as `Array.prototype.sort`: files of one modification time keep the listing order.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.mtime_ms));
    entries.truncate(FILE_LIMIT);
    entries
}

/// Node lists each directory sorted by `localeCompare`: here case-insensitive first, lower case before upper case on a tie.
fn locale_order(left: &str, right: &str) -> Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then_with(|| right.cmp(left))
}

async fn collect(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut entries = rust_cli_fs::dir_entries(directory).await?;
    entries.sort_by(|left, right| {
        locale_order(
            &left.file_name().unwrap_or_default().to_string_lossy(),
            &right.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
    let mut paths = Vec::new();
    for entry in entries {
        let Some(link) = rust_cli_fs::link_stat(&entry).await? else {
            continue;
        };
        let name = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if link.is_dir {
            // Dream run snapshots are not memory entries and may hold superseded file bodies.
            if name.to_lowercase() == JOURNAL_DIRECTORY {
                continue;
            }
            paths.extend(Box::pin(collect(&entry)).await?);
            continue;
        }
        if !is_candidate(&name) {
            continue;
        }
        // A symlink or a special file counts only when what it points at is a regular file; a broken link does not fail the scan.
        if matches!(rust_cli_fs::stat(&entry).await, Ok(Some(stat)) if stat.is_file) {
            paths.push(entry);
        }
    }
    Ok(paths)
}

fn is_candidate(name: &str) -> bool {
    name.ends_with(".md") && name != "MEMORY.md"
}

async fn read_entry(root: &Path, path: &Path) -> Option<ManifestEntry> {
    let stat = rust_cli_fs::stat(path).await.ok().flatten()?;
    let preview = read_preview(path).await?;
    let (description, kind) = parse_front_matter(&preview);
    let filename = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    Some(ManifestEntry {
        filename,
        mtime_ms: i64::try_from(stat.modified_ms.unwrap_or(0)).unwrap_or(i64::MAX),
        description,
        kind,
    })
}

/// The first 30 lines, lossy as text.
async fn read_preview(path: &Path) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let file = rust_cli_fs::open_read(path).await.ok()?;
    let mut bytes = Vec::new();
    file.take(PREVIEW_BYTES)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(
        text.split_inclusive('\n')
            .take(PREVIEW_LINES)
            .collect::<String>(),
    )
}

/// Node `parseMemoryFrontmatter`: a block between a first line `---` and the next line `---`, read as YAML; a failure gives
/// nothing. `description` counts when it is a non-empty string; the type is `metadata.type`, else the top-level `type`, when it
/// is one of the four.
fn parse_front_matter(content: &str) -> (Option<String>, Option<String>) {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let normalized = content.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.first() != Some(&"---") {
        return (None, None);
    }
    let Some(end) = lines.iter().skip(1).position(|line| *line == "---") else {
        return (None, None);
    };
    let block = lines[1..=end].join("\n");
    let Ok(mut documents) = YamlLoader::load_from_str(&block) else {
        return (None, None);
    };
    if documents.len() != 1 {
        return (None, None);
    }
    let Yaml::Hash(map) = documents.remove(0) else {
        return (None, None);
    };
    let key = |name: &str| Yaml::String(name.to_owned());
    let description = match map.get(&key("description")) {
        Some(Yaml::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    };
    let from_metadata = match map.get(&key("metadata")) {
        Some(Yaml::Hash(metadata)) => metadata.get(&key("type")),
        _ => None,
    };
    // `metadata?.type ?? parsed.type`: a null or missing value falls through to the top level.
    let candidate = match from_metadata {
        Some(Yaml::Null) | None => map.get(&key("type")),
        found => found,
    };
    let kind = match candidate {
        Some(Yaml::String(text)) if TYPES.contains(&text.as_str()) => Some(text.clone()),
        _ => None,
    };
    (description, kind)
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
