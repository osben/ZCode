//! Fork: how Node reads a nested AGENTS.md (adapters `fs/index.ts` `readTextFile` with `maxBytes` 16 KiB and
//! `fs/text-metadata.ts`): the first 16 KiB, an incomplete UTF-8 sequence at the cut dropped, the encoding detected,
//! the text decoded and CRLF turned into LF.

use rust_cli_base::text_encoding::{decode, detect};

use crate::nested_node::FILE_BYTES;

/// What a read of one file gave.
pub(crate) struct Read {
    pub content: String,
    /// The length of the bytes that were decoded (after the cut and its trim): the `bytes` of the marker.
    pub bytes_read: usize,
    /// The size of the whole file.
    pub size: u64,
    pub truncated: bool,
}

/// `bytes` are the file (the port reads it whole), `size` the stat size. None: Node's "Unsupported or binary text
/// encoding", the file is skipped.
pub(crate) fn read(bytes: &[u8], size: u64) -> Option<Read> {
    // The file can grow between the stat and the read: what was read decides, so the text is never longer than 16 KiB
    // without its notice (Node decides from its own stat and would send the longer text whole).
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let size = size.max(len);
    let cut = size > FILE_BYTES;
    let limit = usize::try_from(FILE_BYTES).map_or(bytes.len(), |limit| limit.min(bytes.len()));
    let buffer = if cut {
        trim_tail(&bytes[..limit])
    } else {
        bytes
    };
    let encoding = detect(buffer)?;
    let content = decode(buffer, encoding).replace("\r\n", "\n");
    Some(Read {
        content,
        bytes_read: buffer.len(),
        size,
        truncated: cut || size > u64::try_from(buffer.len()).unwrap_or(u64::MAX),
    })
}

/// Node `trimTruncatedUtf8Tail` (`adapters/src/fs/text-metadata.ts`): drops an incomplete UTF-8 sequence at the end of a
/// buffer that a byte limit cut, when what is left is valid UTF-8.
pub(crate) fn trim_tail(bytes: &[u8]) -> &[u8] {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_of_a_cut_character_is_dropped() {
        let text = "ab\u{20ac}".as_bytes();
        assert_eq!(trim_tail(&text[..3]), b"ab");
        assert_eq!(trim_tail(&text[..4]), b"ab");
        assert_eq!(trim_tail(text), text);
        assert_eq!(trim_tail(&[0x61, 0xff, 0xe2]), &[0x61, 0xff, 0xe2]);
    }
}
