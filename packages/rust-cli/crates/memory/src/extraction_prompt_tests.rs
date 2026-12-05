use super::*;
use crate::extraction_golden::{GoldenEntry, golden};

#[test]
fn every_prompt_case_equals_nodes_output() {
    for case in golden().prompt_cases {
        let manifest: Vec<_> = case.manifest.iter().map(GoldenEntry::entry).collect();
        let built =
            build_extraction_prompt(&manifest, case.message_count, case.override_body.as_deref());
        assert_eq!(built, case.expected, "{}", case.name);
    }
}

#[test]
fn the_frozen_fixture_is_the_default_prompt_with_a_manifest() {
    // `extraction-prompt.md` is the provider-visible fixture of Node's tests: one message and a one line manifest whose time is
    // masked.
    let fixture = include_str!("../tests/golden/extraction-prompt.md");
    let entry = ManifestEntry {
        filename: "database-test-policy.md".to_owned(),
        mtime_ms: 1_784_163_723_456,
        description: Some(
            "Database tests must use the real database rather than mocks.".to_owned(),
        ),
        kind: Some("feedback".to_owned()),
    };
    let built = build_extraction_prompt(&[entry], 2, None);
    let masked = built.replace(&iso_timestamp(1_784_163_723_456), "<TIMESTAMP>");
    assert_eq!(masked.trim_end(), fixture.trim_end());
}

#[test]
fn iso_timestamps_follow_to_iso_string() {
    assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_timestamp(1_784_163_723_456), "2026-07-16T01:02:03.456Z");
    assert_eq!(iso_timestamp(-1), "1969-12-31T23:59:59.999Z");
    assert_eq!(iso_timestamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
    assert_eq!(
        iso_timestamp(253_402_300_799_999),
        "9999-12-31T23:59:59.999Z"
    );
    assert_eq!(
        iso_timestamp(253_402_300_800_000),
        "+010000-01-01T00:00:00.000Z"
    );
    assert_eq!(
        iso_timestamp(-62_198_755_200_000),
        "-000001-01-01T00:00:00.000Z"
    );
}

#[test]
fn a_manifest_line_has_the_type_prefix_only_when_there_is_a_type() {
    let typed = ManifestEntry {
        filename: "a.md".to_owned(),
        mtime_ms: 0,
        description: None,
        kind: Some("user".to_owned()),
    };
    let plain = ManifestEntry {
        filename: "b.md".to_owned(),
        mtime_ms: 0,
        description: Some("d".to_owned()),
        kind: None,
    };
    assert_eq!(
        format_manifest(&[typed, plain]),
        "- [user] a.md (1970-01-01T00:00:00.000Z)\n- b.md (1970-01-01T00:00:00.000Z): d"
    );
}
