//! Fork: how Node reads a startup instruction file (specs/fork-rust-agent-parity.md, "Project instruction file lookup on
//! the desktop app-server", section "Sources"). Used only under [`crate::config::InstructionLookup::Node`]: the raw bytes of
//! the file, cut at a byte limit, with no frontmatter, no comment stripping, no `@include` and no extension filter. A
//! nested `AGENTS.md` is read by `nested_node_read.rs`.

use rust_cli_kernel_api::env_files::FileKind;

use crate::rules::{Kind, RuleFile, Walk};

/// Node `DEFAULT_MAX_BYTES` (`adapters/src/context/index.ts`): the first bytes of a startup file that are read.
const STARTUP_MAX_BYTES: u64 = 100 * 1024;
/// JavaScript `String.prototype.trim`: the white space of ECMAScript, which has U+FEFF (a BOM) and not U+0085.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// Node `readInstructionSource` and `buildInstructionSourceFile`: the first 100 KiB as UTF-8; a longer file gets the
/// truncation line; the body is trimmed and an empty body is not announced.
fn startup_body(bytes: &[u8], size: u64) -> Option<String> {
    let take = usize::try_from(STARTUP_MAX_BYTES).map_or(bytes.len(), |max| max.min(bytes.len()));
    let mut body = String::from_utf8_lossy(&bytes[..take]).into_owned();
    if size > STARTUP_MAX_BYTES {
        body.push_str("\n\n[File truncated: AGENTS.md]");
    }
    let trimmed = js_trim(&body);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

impl Walk<'_, '_> {
    /// The file as Node reads it at the start of a session. None for a path that is processed already, not a file,
    /// unreadable or empty.
    pub(crate) async fn node_file(&mut self, path: String, kind: Kind) -> Option<RuleFile> {
        if !self.mark(&path) {
            return None;
        }
        match self.scope.stat_kind(&path).await? {
            (FileKind::File, size) => {
                let bytes = self.scope.read_bytes(&path).await?;
                let content = startup_body(&bytes, size)?;
                Some(RuleFile {
                    path,
                    kind,
                    content,
                    globs: None,
                    parent: None,
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_trim_strips_a_bom_and_keeps_next_line() {
        assert_eq!(js_trim("\u{feff} a \u{2028}"), "a");
        assert_eq!(js_trim("\u{85}a"), "\u{85}a");
    }
}
