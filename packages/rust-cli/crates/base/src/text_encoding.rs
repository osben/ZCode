//! Fork: Node's text encoding detection (`adapters/src/fs/text-metadata.ts` `detectTextEncoding`). The desktop text
//! attachments and the nested AGENTS.md reader both read files the way Node's file system adapter does.

use encoding_rs::{Encoding, GB18030, GBK, UTF_8, UTF_16LE};

const BINARY_CONTROL_BYTE_THRESHOLD: f64 = 0.3;
const MAX_DETECTION_TRAILING_DROP_BYTES: usize = 3;

/// Node `detectTextEncoding`: `None` is Node's "Unsupported or binary text encoding". The BOMs are checked before the
/// binary test (UTF-16 holds NUL bytes).
pub fn detect(buffer: &[u8]) -> Option<&'static Encoding> {
    if buffer.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Some(UTF_8);
    }
    if buffer.starts_with(&[0xff, 0xfe]) {
        return Some(UTF_16LE);
    }
    if looks_like_binary(buffer) {
        return None;
    }
    if std::str::from_utf8(buffer).is_ok() {
        return Some(UTF_8);
    }
    // Node tries gb2312, gbk, gb18030 (iconv-lite); in encoding_rs gb2312 is a label of GBK.
    [GBK, GB18030]
        .into_iter()
        .find(|encoding| round_trips(buffer, encoding))
}

/// The text of `buffer` in `encoding`, as Node's `buffer.toString(encoding)` and iconv-lite give it: a BOM stays a U+FEFF
/// character, and bytes that do not decode become U+FFFD (detection has ruled the common cases out).
pub fn decode(buffer: &[u8], encoding: &'static Encoding) -> String {
    // Node's UTF-16LE decoder ignores an odd trailing byte; encoding_rs would turn it into U+FFFD.
    let whole = if encoding == UTF_16LE && buffer.len() % 2 == 1 {
        &buffer[..buffer.len() - 1]
    } else {
        buffer
    };
    encoding.decode_without_bom_handling(whole).0.into_owned()
}

fn looks_like_binary(buffer: &[u8]) -> bool {
    if buffer.is_empty() {
        return false;
    }
    let mut control = 0usize;
    for &byte in buffer {
        if byte == 0 {
            return true;
        }
        if byte < 0x09 || (byte > 0x0d && byte < 0x20) {
            control += 1;
        }
    }
    control as f64 / buffer.len() as f64 > BINARY_CONTROL_BYTE_THRESHOLD
}

/// Node `roundTripsWithOptionalTrailingDrop`: the bytes, less up to 3 trailing ones (a cut multi-byte character),
/// decode and encode back to themselves. encoding_rs encodes an unmappable character as `&#…;`, so that is a failure
/// too.
fn round_trips(buffer: &[u8], encoding: &'static Encoding) -> bool {
    (0..=MAX_DETECTION_TRAILING_DROP_BYTES.min(buffer.len())).any(|drop| {
        let candidate = &buffer[..buffer.len() - drop];
        if candidate.is_empty() {
            return false;
        }
        let (decoded, malformed) = encoding.decode_without_bom_handling(candidate);
        if malformed {
            return false;
        }
        let (encoded, _, unmappable) = encoding.encode(&decoded);
        !unmappable && encoded.as_ref() == candidate
    })
}

#[cfg(test)]
#[path = "text_encoding_tests.rs"]
mod tests;
