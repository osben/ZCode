//! Fork: how Node reads an instruction file (specs/fork-rust-agent-parity.md, "Project instruction file lookup on the
//! desktop app-server", section "Sources"). Used only under [`crate::config::InstructionLookup::Node`]: the raw bytes of
//! the file, cut at a byte limit, with no frontmatter, no comment stripping, no `@include` and no extension filter.

use rust_cli_kernel_api::env_files::FileKind;

use crate::rules::{Kind, RuleFile, Walk};

/// Node `DEFAULT_MAX_BYTES` (`adapters/src/context/index.ts`): the first bytes of a startup file that are read.
const STARTUP_MAX_BYTES: u64 = 100 * 1024;
/// Node `NESTED_INSTRUCTION_MAX_FILE_BYTES` (`core/src/context/nested-instructions/discover.ts`).
const NESTED_MAX_BYTES: u64 = 16 * 1024;

/// Which of Node's two readers reads the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cap {
    /// The user file and the Project file loaded at the start of a session.
    Startup,
    /// A nested `AGENTS.md` that a tool call brought in.
    Nested,
}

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

/// Node `trimTruncatedUtf8Tail` (`adapters/src/fs/text-metadata.ts`): drops an incomplete UTF-8 sequence at the end of a
/// buffer that a byte limit cut, when what is left is valid UTF-8.
fn trim_tail(bytes: &[u8]) -> &[u8] {
    for back in 1..=3.min(bytes.len()) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xc0 == 0x80 {
            continue;
        }
        let length = match byte {
            0xf0.. => 4,
            0xe0.. => 3,
            0xc0.. => 2,
            _ => 1,
        };
        if length <= back {
            return bytes;
        }
        let prefix = &bytes[..bytes.len() - back];
        return if std::str::from_utf8(prefix).is_ok() {
            prefix
        } else {
            bytes
        };
    }
    bytes
}

/// Node's nested read (`readTextFile` with `maxBytes` 16 KiB, then `buildReminderBody`): a cut at a character boundary,
/// LF line ends, no trailing newlines, and for a cut file the notice line.
fn nested_body(bytes: &[u8], size: u64) -> Option<String> {
    let take = usize::try_from(NESTED_MAX_BYTES).map_or(bytes.len(), |max| max.min(bytes.len()));
    let truncated = size > NESTED_MAX_BYTES;
    let cut = &bytes[..take];
    let cut = if truncated { trim_tail(cut) } else { cut };
    // The text reader refuses a file with a NUL byte (it looks binary), unless it starts with a UTF-8 BOM.
    if !cut.starts_with(&[0xef, 0xbb, 0xbf]) && cut.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(cut).replace("\r\n", "\n");
    let mut body = text.trim_end_matches('\n').to_owned();
    if truncated {
        body.push_str(&format!(
            "\n[truncated: showing first {} of {size} bytes]",
            cut.len()
        ));
    }
    (!body.is_empty()).then_some(body)
}

impl Walk<'_, '_> {
    /// The file as Node reads it. None for a path that is processed already, not a file, unreadable or empty.
    pub(crate) async fn node_file(
        &mut self,
        path: String,
        kind: Kind,
        cap: Cap,
    ) -> Option<RuleFile> {
        if !self.mark(&path) {
            return None;
        }
        match self.scope.stat_kind(&path).await? {
            (FileKind::File, size) => {
                let bytes = self.scope.read_bytes(&path).await?;
                let content = match cap {
                    Cap::Startup => startup_body(&bytes, size),
                    Cap::Nested => nested_body(&bytes, size),
                }?;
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

    #[test]
    fn the_tail_of_a_cut_character_is_dropped() {
        let text = "ab\u{20ac}".as_bytes();
        assert_eq!(trim_tail(&text[..3]), b"ab");
        assert_eq!(trim_tail(&text[..4]), b"ab");
        assert_eq!(trim_tail(text), text);
        assert_eq!(trim_tail(&[0x61, 0xff, 0xe2]), &[0x61, 0xff, 0xe2]);
    }
}
