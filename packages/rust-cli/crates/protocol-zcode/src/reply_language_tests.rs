//! The Host's reply language reader (specs/fork-rust-reply-language.md, rules L4 and L5, acceptance cases 3 and 7).

use std::sync::Arc;
use std::time::Duration;

use rust_cli_base::TaskScope;
use rust_cli_kernel_api::ids::SessionId;
use rust_cli_kernel_api::testing::FixedClock;
use rust_cli_protocol_core::connection::{self, Options, Reply, Service};
use rust_cli_protocol_core::rpc::RpcError;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};

use super::*;

const SESSION: &str = "sess_main";

struct Nothing;

#[async_trait::async_trait]
impl Service for Nothing {
    async fn request(&self, method: &str, _params: Value) -> Result<Reply, RpcError> {
        Err(RpcError::method_not_found(method))
    }
}

/// The Host double: reads the agent's reverse requests; the test decides the replies.
struct Host {
    write: DuplexStream,
    lines: Lines<BufReader<DuplexStream>>,
}

impl Host {
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("the agent sent a request")
            .unwrap()
            .expect("the connection is open");
        serde_json::from_str(&line).unwrap()
    }

    async fn send(&mut self, frame: Value) {
        self.write
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn answer(&mut self, request: &Value, result: Value) {
        self.send(json!({"id": request["id"], "result": result}))
            .await;
    }

    async fn fail(&mut self, request: &Value, code: i64) {
        self.send(json!({"id": request["id"], "error": {"code": code, "message": "no"}}))
            .await;
    }
}

fn connect(limit: Duration) -> (Arc<HostReplyLanguage>, Host, TaskScope) {
    let scope = TaskScope::root("test", |_| {});
    let (host_out, agent_in) = duplex(1 << 20);
    let (agent_out, host_in) = duplex(1 << 20);
    let (peer, _writer) = connection::start(agent_out, &scope.spawner(), Options::default());
    drop(scope.spawner().spawn(
        "serve",
        connection::serve(
            BufReader::new(agent_in),
            peer.clone(),
            Arc::new(Nothing),
            scope.spawner(),
            Options::default(),
        ),
    ));
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(1))));
    let source = Arc::new(HostReplyLanguage::with_limit(context, limit));
    let host = Host {
        write: host_out,
        lines: BufReader::new(host_in).lines(),
    };
    (source, host, scope)
}

/// Like [`connect`], with a Host that promised the attach acknowledgement (`ZCODE_HOST_ATTACH_ACK=1`).
fn connect_attached(limit: Duration) -> (Arc<HostReplyLanguage>, Host, TaskScope) {
    let scope = TaskScope::root("test", |_| {});
    let (host_out, agent_in) = duplex(1 << 20);
    let (agent_out, host_in) = duplex(1 << 20);
    let (peer, _writer) = connection::start(agent_out, &scope.spawner(), Options::default());
    let context = Arc::new(Context::new(peer, Arc::new(FixedClock(1))));
    context.expect_host_attach();
    drop(scope.spawner().spawn(
        "serve",
        crate::attach::serve_attached(
            BufReader::new(agent_in),
            context.clone(),
            Arc::new(Nothing),
            scope.spawner(),
            Options::default(),
        ),
    ));
    let source = Arc::new(HostReplyLanguage::with_limit(context, limit));
    let host = Host {
        write: host_out,
        lines: BufReader::new(host_in).lines(),
    };
    (source, host, scope)
}

fn reading(
    source: &Arc<HostReplyLanguage>,
) -> tokio::task::JoinHandle<Result<Option<String>, String>> {
    let source = source.clone();
    tokio::spawn(async move { source.read(&SessionId::new(SESSION)).await })
}

#[test]
fn the_default_bound_is_nodes_two_seconds() {
    assert_eq!(LIMIT, Duration::from_millis(2000));
    assert_eq!(READ, "session/readReplyLanguage");
}

/// Node's own zod schema decided every case of the golden.
#[test]
fn every_reply_is_valid_or_not_as_nodes_schema_says() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../context/tests/golden/reply-language.json"
    ))
    .unwrap();
    let cases = golden["replies"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let parsed = parse_reply(&case["reply"]);
        assert_eq!(parsed.is_ok(), case["valid"] == true, "{name}: {parsed:?}");
        if let Ok(language) = parsed {
            assert_eq!(
                language.as_deref(),
                case["language"].as_str(),
                "{name}: the language is the trimmed value"
            );
        }
    }
}

#[tokio::test]
async fn the_request_carries_the_session_and_a_language_comes_back_trimmed() {
    let (source, mut host, _scope) = connect(Duration::from_millis(500));
    let asking = reading(&source);
    let request = host.next().await;
    assert_eq!(request["method"], READ);
    assert_eq!(request["params"], json!({"sessionId": SESSION}));
    host.answer(&request, json!({"language": "  日本語 "}))
        .await;
    assert_eq!(asking.await.unwrap(), Ok(Some("日本語".to_owned())));
}

#[tokio::test]
async fn null_is_not_set() {
    let (source, mut host, _scope) = connect(Duration::from_millis(500));
    let asking = reading(&source);
    let request = host.next().await;
    host.answer(&request, json!({"language": null})).await;
    assert_eq!(asking.await.unwrap(), Ok(None));
}

/// Nothing is cached: two reads are two requests, and the second one sees the new value.
#[tokio::test]
async fn every_read_asks_the_host_again() {
    let (source, mut host, _scope) = connect(Duration::from_millis(500));
    for language in ["English", "Deutsch"] {
        let asking = reading(&source);
        let request = host.next().await;
        assert_eq!(request["method"], READ);
        host.answer(&request, json!({"language": language})).await;
        assert_eq!(asking.await.unwrap(), Ok(Some(language.to_owned())));
    }
}

/// Node's reader throws on any error and core skips: even "method not found" is a failure, never "not set".
#[tokio::test]
async fn every_json_rpc_error_is_a_failure() {
    let (source, mut host, _scope) = connect(Duration::from_millis(500));
    for code in [-32601, -32020, -32603, -32602] {
        let asking = reading(&source);
        let request = host.next().await;
        host.fail(&request, code).await;
        let error = asking.await.unwrap().unwrap_err();
        assert_eq!(
            error,
            format!("session/readReplyLanguage failed (JSON-RPC error {code}: no)")
        );
    }
}

#[tokio::test]
async fn an_invalid_reply_is_a_failure() {
    let (source, mut host, _scope) = connect(Duration::from_millis(500));
    for reply in [
        json!({"language": "   "}),
        json!({"language": "English", "extra": true}),
        json!({}),
        json!({"language": 7}),
        json!("English"),
    ] {
        let asking = reading(&source);
        let request = host.next().await;
        host.answer(&request, reply.clone()).await;
        let error = asking.await.unwrap().unwrap_err();
        assert!(
            error.starts_with("invalid session/readReplyLanguage reply: "),
            "{reply}: {error}"
        );
    }
}

#[tokio::test]
async fn a_silent_host_times_out() {
    let (source, mut host, _scope) = connect(Duration::from_millis(100));
    let asking = reading(&source);
    let _ = host.next().await;
    assert_eq!(
        asking.await.unwrap(),
        Err("session/readReplyLanguage did not reply in time".to_owned())
    );
}

/// A Host that promised the attach acknowledgement drops requests sent before it, so the read waits for it inside the same
/// bound; no acknowledgement in time sends nothing.
#[tokio::test]
async fn the_read_waits_for_a_late_attach_ack_inside_its_bound() {
    let (source, mut host, _scope) = connect_attached(Duration::from_secs(5));
    let asking = reading(&source);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), host.lines.next_line())
            .await
            .is_err(),
        "nothing is sent before the acknowledgement"
    );
    host.send(
        json!({"method": crate::attach::HOST_ATTACHED, "params": {"credentialCipher": false}}),
    )
    .await;
    let request = host.next().await;
    assert_eq!(request["method"], READ);
    host.answer(&request, json!({"language": "English"})).await;
    assert_eq!(asking.await.unwrap(), Ok(Some("English".to_owned())));
}

#[tokio::test]
async fn a_missing_attach_ack_fails_and_sends_nothing() {
    let (source, mut host, _scope) = connect_attached(Duration::from_millis(100));
    let error = reading(&source).await.unwrap().unwrap_err();
    assert_eq!(
        error,
        "the host did not acknowledge the attach in time before session/readReplyLanguage"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), host.lines.next_line())
            .await
            .is_err(),
        "nothing reached the Host"
    );
}
