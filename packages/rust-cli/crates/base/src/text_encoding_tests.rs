use super::*;

fn gbk(text: &str) -> Vec<u8> {
    GBK.encode(text).0.into_owned()
}

#[test]
fn encodings_are_detected_in_nodes_order() {
    assert_eq!(detect(b"\xef\xbb\xbfplain"), Some(UTF_8));
    // A UTF-16LE BOM wins over the NUL bytes that would make it binary.
    assert_eq!(detect(b"\xff\xfea\x00b\x00"), Some(UTF_16LE));
    assert_eq!(detect(b"a\x00b"), None);
    assert_eq!(detect(b"\x01\x02\x03a"), None);
    assert_eq!(detect("中文 text".as_bytes()), Some(UTF_8));
    assert_eq!(detect(&gbk("中文 text")), Some(GBK));
    // A GBK file cut inside a two-byte character still round-trips once the cut byte is dropped.
    let mut cut = gbk("中文");
    cut.push(0xd6);
    assert_eq!(detect(&cut), Some(GBK));
    // Four-byte GB18030 sequences have no GBK form.
    let gb18030 = GB18030.encode("中😀").0.into_owned();
    assert_eq!(detect(&gb18030), Some(GB18030));
    assert_eq!(detect(b"\x81"), None);
}

#[test]
fn an_empty_buffer_is_utf8_and_text_with_exactly_thirty_percent_control_bytes_is_text() {
    assert_eq!(detect(b""), Some(UTF_8));
    let mut thirty = vec![1u8; 30];
    thirty.extend(vec![b'a'; 70]);
    assert_eq!(detect(&thirty), Some(UTF_8));
    let mut more = vec![1u8; 31];
    more.extend(vec![b'a'; 69]);
    assert_eq!(detect(&more), None);
}

#[test]
fn decoding_keeps_a_bom_and_drops_an_odd_utf16_byte_like_node() {
    assert_eq!(decode(b"\xef\xbb\xbfa", UTF_8), "\u{feff}a");
    assert_eq!(decode(b"\xff\xfea\x00b\x00", UTF_16LE), "\u{feff}ab");
    assert_eq!(decode(b"\xff\xfea\x00b\x00\xff", UTF_16LE), "\u{feff}ab");
    assert_eq!(decode(&gbk("中文"), GBK), "中文");
}
