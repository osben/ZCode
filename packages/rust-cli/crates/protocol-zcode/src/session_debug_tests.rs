//! The records behind `session/debug` (specs/fork-rust-session-debug.md): the subagent children's FIFO against the
//! goldens Node's own code wrote (`scripts/rust-cli/session-debug-goldens.ts`), and the record's own rules.

use rust_cli_kernel_api::ids::MessageId;
use rust_cli_kernel_api::message::Usage;
use rust_cli_kernel_api::metering::{CallStatus, ModelCall};
use rust_cli_kernel_api::model::{ModelError, ModelNotice, ModelSelection, QuerySource};
use rust_cli_kernel_api::side_request::SideSource;
use serde_json::{Value, json};

use super::{ChildDebug, Identity, Moment, SessionDebug};

const GOLDEN: &str = include_str!("../tests/golden/session-debug.json");

fn numbers_as_floats(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64().unwrap()),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_floats).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, item)| (key.clone(), numbers_as_floats(item)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn source_of(name: &str) -> QuerySource {
    match name {
        "main_turn" => QuerySource::MainThread,
        "subagent" => QuerySource::Subagent("agent_1".to_owned()),
        "compact" => QuerySource::Compact,
        "session_title" => QuerySource::Side(SideSource::SessionTitle),
        other => panic!("golden source {other}"),
    }
}

fn call_of(item: &Value) -> ModelCall {
    let mut call = ModelCall::new(
        MessageId::new(item["requestId"].as_str().unwrap()),
        source_of(item["source"].as_str().unwrap()),
        ModelSelection::new(
            item["providerId"].as_str().unwrap().to_owned(),
            item["modelId"].as_str().unwrap().to_owned(),
        ),
        item["startedAtMs"].as_u64().unwrap(),
        item["completedAtMs"].as_u64().unwrap(),
        CallStatus::Completed,
    );
    call.first_content_at_ms = item["firstContentAtMs"].as_u64();
    call.retries = u32::try_from(item["retries"].as_u64().unwrap()).unwrap();
    call.usage = item["usage"].as_object().map(|usage| Usage {
        input_tokens: usage["input"].as_u64().unwrap(),
        output_tokens: usage["output"].as_u64().unwrap(),
        cache_creation_input_tokens: usage["cacheWrite"].as_u64().unwrap(),
        cache_read_input_tokens: usage["cacheRead"].as_u64().unwrap(),
    });
    call
}

/// The notice a golden step reads as (a retry message is the error's `Display`).
fn notice_of(kind: &str, item: &Value) -> ModelNotice {
    match kind {
        "retrying" => {
            let message = item["message"].as_str().unwrap();
            let error = message.strip_prefix("server error 503: ").map_or_else(
                || ModelError::Network {
                    message: message.to_owned(),
                },
                |text| ModelError::Server {
                    status: 503,
                    message: text.to_owned(),
                },
            );
            ModelNotice::Retrying {
                attempt: u32::try_from(item["attempt"].as_u64().unwrap()).unwrap(),
                max_retries: 5,
                delay_ms: item["delayMs"].as_u64().unwrap(),
                error,
            }
        }
        "stalled" => ModelNotice::Stalled { retry_in_ms: 3_000 },
        other => panic!("golden notice {other}"),
    }
}

/// The children of each golden scenario, observed in order and read at the end: Node's FIFO of 16 forgets the oldest
/// new child, and a child observed again keeps its place.
#[test]
fn the_children_are_the_ones_node_keeps() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let scenarios = golden["children"].as_array().unwrap();
    assert!(scenarios.len() >= 3);
    for scenario in scenarios {
        let children = ChildDebug::default();
        let entries = scenario["children"].as_array().unwrap();
        for child in entries {
            let id = child["sessionId"].as_str().unwrap();
            for item in child["calls"].as_array().unwrap() {
                let trace = item["traceId"].as_str().unwrap();
                match item["notice"].as_str() {
                    Some(kind) => children.notice(
                        id,
                        &notice_of(kind, item),
                        &Identity {
                            trace_id: trace,
                            query_id: None,
                            provider: item["providerId"].as_str().unwrap(),
                            model: item["modelId"].as_str().unwrap(),
                            source: "subagent",
                            now_ms: item["atMs"].as_u64().unwrap(),
                        },
                    ),
                    None => children.observe(id, &call_of(item), trace),
                }
            }
        }
        for child in entries {
            let id = child["sessionId"].as_str().unwrap();
            let actual = children.snapshot(id).map(|value| numbers_as_floats(&value));
            let expected =
                (!child["snapshot"].is_null()).then(|| numbers_as_floats(&child["snapshot"]));
            assert_eq!(actual, expected, "{} / {id}", scenario["name"]);
        }
    }
}

fn call(id: &str, source: QuerySource) -> ModelCall {
    let mut call = ModelCall::new(
        MessageId::new(id),
        source,
        ModelSelection::new("p".to_owned(), "m".to_owned()),
        100,
        200,
        CallStatus::Completed,
    );
    call.usage = Some(Usage {
        input_tokens: 10,
        output_tokens: 5,
        ..Usage::default()
    });
    call
}

fn moment() -> Moment<'static> {
    Moment {
        trace_id: "turn_1",
        query_id: Some("command_1"),
    }
}

/// Only a main thread request makes a round (Node: `querySource === "main_turn"`). A subagent child's own requests carry
/// `subagent`, so a child's record has entries and no rounds.
#[test]
fn only_a_main_thread_request_makes_a_round() {
    let mut main = SessionDebug::new("main");
    main.observe(&call("a", QuerySource::MainThread), &moment());
    main.observe(&call("b", QuerySource::Subagent("x".into())), &moment());
    main.observe(&call("c", QuerySource::Compact), &moment());
    let snapshot = main.snapshot();
    assert_eq!(snapshot["rounds"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["networkEntries"].as_array().unwrap().len(), 3);
    assert_eq!(snapshot["networkEntries"][1]["querySource"], "subagent");

    let children = ChildDebug::default();
    children.observe(
        "child",
        &call("b", QuerySource::Subagent("x".into())),
        "turn_c",
    );
    let snapshot = children.snapshot("child").unwrap();
    assert_eq!(snapshot["rounds"], json!([]));
    assert_eq!(snapshot["cache"], Value::Null);
    assert_eq!(snapshot["networkEntries"][0]["querySource"], "subagent");
}

/// The query id is the turn's command, for the main turn requests of a main session only.
#[test]
fn the_query_id_is_only_on_main_turn_entries() {
    let mut main = SessionDebug::new("main");
    main.observe(&call("a", QuerySource::MainThread), &moment());
    main.observe(&call("b", QuerySource::Compact), &moment());
    let snapshot = main.snapshot();
    assert_eq!(snapshot["networkEntries"][0]["queryId"], "command_1");
    assert!(snapshot["networkEntries"][1].get("queryId").is_none());
}

/// Nothing a request cannot know is invented: no headers, status, base URL, transport, max attempts or reasoning tokens.
#[test]
fn an_entry_holds_only_what_the_request_knows() {
    let mut main = SessionDebug::new("main");
    main.observe(&call("a", QuerySource::MainThread), &moment());
    let snapshot = main.snapshot();
    let mut keys: Vec<&str> = snapshot["networkEntries"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "attempt",
            "durationMs",
            "eventKey",
            "modelId",
            "providerId",
            "queryId",
            "querySource",
            "recordedAt",
            "requestHeaderCount",
            "requestHeaders",
            "requestId",
            "responseHeaderCount",
            "responseHeaders",
            "statusType",
            "timestamp",
            "traceId",
        ]
    );
    assert!(
        snapshot["rounds"][0]["usage"]
            .get("reasoningTokens")
            .is_none()
    );
}

#[test]
fn the_timestamp_is_iso_8601_with_milliseconds() {
    assert_eq!(super::iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(super::iso(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
    assert_eq!(super::iso(4_102_444_799_999), "2099-12-31T23:59:59.999Z");
}

/// Replays are never observed twice, and the key set forgets its oldest key past 2000.
#[test]
fn a_request_id_is_recorded_once_and_the_key_set_is_bounded() {
    let mut main = SessionDebug::new("main");
    main.observe(&call("a", QuerySource::MainThread), &moment());
    main.observe(&call("a", QuerySource::MainThread), &moment());
    assert_eq!(main.snapshot()["rounds"].as_array().unwrap().len(), 1);
    for index in 0..2_000 {
        main.observe(&call(&format!("k{index}"), QuerySource::Compact), &moment());
    }
    // "a" was the oldest of 2001 keys: forgotten, so it is recorded again.
    main.observe(&call("a", QuerySource::Compact), &moment());
    assert_eq!(main.network.len(), 100);
    assert_eq!(main.network.back().unwrap()["requestId"], "a");
}

/// The notices that are not entries: the transport's `Resumed` and `FirstContent` change nothing.
#[test]
fn only_a_retry_and_a_stall_are_entries() {
    let mut main = SessionDebug::new("main");
    let who = Identity {
        trace_id: "turn_1",
        query_id: None,
        provider: "p",
        model: "m",
        source: "main_turn",
        now_ms: 7,
    };
    main.notice(&ModelNotice::Resumed, &who);
    main.notice(&ModelNotice::FirstContent, &who);
    assert!(!main.has_records());
    main.notice(&ModelNotice::Stalled { retry_in_ms: 1 }, &who);
    assert_eq!(
        main.snapshot()["networkEntries"].as_array().unwrap().len(),
        1
    );
    assert_eq!(main.snapshot()["cache"], Value::Null);
}
