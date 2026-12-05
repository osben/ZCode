//! Fork: the official-auth relay (specs/fork-rust-official-auth-plugins.md). Fake tokens only.

use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tracing::field::Field;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

use super::*;

/// The log test installs a subscriber and a callsite cache rebuild; a relay running beside it would cache "never" for a
/// callsite under its feet, so the tests of this file run one at a time, each on its own runtime.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serially<F: std::future::Future<Output = ()>>(test: F) {
    let _serial = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}

const FAKE_TOKEN: &str = "FAKE-TOKEN-do-not-leak-0001";

fn params() -> Value {
    json!({
        "requestKey": "helper-1",
        "requestId": "official-mcp-auth:1",
        "workspace": {"workspacePath": "/w", "workspaceIdentity": "remote:ws-1", "workspaceKey": "remote:ws-1"},
        "pluginId": "image-search@zcode-plugins-official",
        "mcpKey": "image_search",
        "targetOrigin": "https://zcode.example.test",
    })
}

fn headers_answer() -> Value {
    json!({"ok": true, "headers": {"Authorization": format!("Bearer {FAKE_TOKEN}"), "Bigmodel-Target-Type": "PERSONAL"}})
}

/// Runs the relay with a Host that records what it was asked and answers `answer`.
async fn relayed(
    params: &Value,
    owned: bool,
    answer: Result<Value, String>,
) -> (Value, Vec<Value>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    let out = relay(
        params,
        move |_| owned,
        move |forwarded| async move {
            seen.lock().unwrap().push(forwarded);
            answer
        },
    )
    .await;
    let asked = asked.lock().unwrap().clone();
    (out, asked)
}

fn unavailable() -> Value {
    json!({"ok": false, "reason": "official_auth_unavailable"})
}

/// AO-03: the Host gets the params as the helper built them (without the helper's correlation key) and its answer comes
/// back unchanged.
async fn the_host_answer_comes_back_unchanged() {
    let (out, asked) = relayed(&params(), true, Ok(headers_answer())).await;
    assert_eq!(out, headers_answer());
    let mut expected = params();
    expected.as_object_mut().unwrap().remove("requestKey");
    assert_eq!(asked, [expected]);
    for reason in [
        "official_auth_unavailable",
        "official_auth_plan_required",
        "official_mcp_origin_untrusted",
    ] {
        let answer = json!({"ok": false, "reason": reason});
        assert_eq!(relayed(&params(), true, Ok(answer.clone())).await.0, answer);
    }
}

async fn a_plugin_command_request_has_no_mcp_key() {
    let mut command = params();
    let object = command.as_object_mut().unwrap();
    object.remove("mcpKey");
    object.insert("consumer".to_owned(), json!("plugin-command"));
    assert_eq!(
        relayed(&command, true, Ok(headers_answer())).await.0,
        headers_answer()
    );
    command["mcpKey"] = json!("image_search");
    let (out, asked) = relayed(&command, true, Ok(headers_answer())).await;
    assert_eq!(out, unavailable());
    assert!(asked.is_empty());
}

/// AO-04: a workspace Rust did not name to the helper never reaches the Host.
async fn a_workspace_the_agent_did_not_give_the_helper_is_refused() {
    let (out, asked) = relayed(&params(), false, Ok(headers_answer())).await;
    assert_eq!(out, unavailable());
    assert!(asked.is_empty());
}

/// AO-05: no failure of the Host or of the answer shows as anything but "unavailable", with no text of the failure.
async fn every_failure_is_unavailable() {
    let (out, asked) = relayed(&params(), true, Err("did not reply in time".to_owned())).await;
    assert_eq!(out, unavailable());
    assert_eq!(asked.len(), 1);
    for answer in [
        json!(null),
        json!("ok"),
        json!({"ok": true}),
        json!({"ok": true, "headers": {"A": 1}}),
        json!({"ok": true, "headers": {"A": "b"}, "extra": 1}),
        json!({"ok": false, "reason": "something_else"}),
        json!({"ok": false}),
        json!({"ok": false, "reason": "official_auth_unavailable", "message": FAKE_TOKEN}),
        json!({"headers": {"A": "b"}}),
    ] {
        assert_eq!(
            relayed(&params(), true, Ok(answer.clone())).await.0,
            unavailable(),
            "{answer}"
        );
    }
}

/// The helper's params are checked like the Host's strict schema; a refusal never asks the Host.
async fn malformed_params_are_refused_without_asking_the_host() {
    let mut cases = Vec::new();
    let mut with = |edit: &dyn Fn(&mut Value)| {
        let mut value = params();
        edit(&mut value);
        cases.push(value);
    };
    with(&|v| {
        v["extra"] = json!(1);
    });
    with(&|v| {
        v["workspace"]["extra"] = json!(1);
    });
    with(&|v| {
        v["consumer"] = json!("browser");
    });
    with(&|v| {
        v.as_object_mut().unwrap().remove("mcpKey");
    });
    with(&|v| {
        v["requestId"] = json!("");
    });
    with(&|v| {
        v["pluginId"] = json!(7);
    });
    with(&|v| {
        v["targetOrigin"] = json!(" ");
    });
    with(&|v| {
        v["workspace"]["workspaceKey"] = json!("");
    });
    with(&|v| {
        v["workspace"]["workspacePath"] = json!(null);
    });
    with(&|v| {
        v["workspace"]["workspaceIdentity"] = json!("");
    });
    with(&|v| {
        v.as_object_mut().unwrap().remove("workspace");
    });
    // Node's key rule: the key is the identity (trimmed), else the path, of the same params.
    with(&|v| {
        v["workspace"]["workspaceKey"] = json!("/w");
    });
    with(&|v| {
        v["workspace"]
            .as_object_mut()
            .unwrap()
            .remove("workspaceIdentity");
        v["workspace"]["workspaceKey"] = json!("remote:ws-1");
    });
    cases.push(json!(["not", "an", "object"]));
    for case in cases {
        let (out, asked) = relayed(&case, true, Ok(headers_answer())).await;
        assert_eq!(out, unavailable(), "{case}");
        assert!(asked.is_empty(), "{case}");
    }
}

/// Every event of any level, as `name = Debug(value)` text.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

impl Subscriber for Events {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn register_callsite(&self, _: &'static Metadata<'static>) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::always()
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut text = event.metadata().name().to_string();
        event.record(&mut |field: &Field, value: &dyn Debug| {
            text.push_str(&format!(" {}={value:?}", field.name()));
        });
        self.0.lock().unwrap().push(text);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// AO-07: no log line of any path carries a header value, even when the Host or the helper puts one where it does not
/// belong (an error text, an unknown field).
async fn no_log_line_carries_a_header_value() {
    let events = Events::default();
    let _guard = tracing::subscriber::set_default(events.clone());
    // Another test may have hit a callsite with no subscriber and cached "never" for it.
    tracing::callsite::rebuild_interest_cache();
    relayed(&params(), true, Ok(headers_answer())).await;
    relayed(&params(), false, Ok(headers_answer())).await;
    relayed(&params(), true, Err("code -32603".to_owned())).await;
    relayed(
        &params(),
        true,
        Ok(json!({"ok": false, "reason": FAKE_TOKEN})),
    )
    .await;
    relayed(
        &params(),
        true,
        Ok(json!({"ok": true, "headers": {"A": FAKE_TOKEN}, "extra": FAKE_TOKEN})),
    )
    .await;
    let mut poisoned = params();
    poisoned["extra"] = json!(FAKE_TOKEN);
    relayed(&poisoned, true, Ok(headers_answer())).await;
    let logged = events.0.lock().unwrap().clone();
    assert!(logged.len() >= 5, "{logged:?}");
    assert!(
        logged.iter().all(|line| !line.contains(FAKE_TOKEN)),
        "{logged:?}"
    );
}

#[test]
fn the_host_answer_comes_back_unchanged_serially() {
    serially(the_host_answer_comes_back_unchanged());
}

#[test]
fn a_plugin_command_request_has_no_mcp_key_serially() {
    serially(a_plugin_command_request_has_no_mcp_key());
}

#[test]
fn a_workspace_the_agent_did_not_give_the_helper_is_refused_serially() {
    serially(a_workspace_the_agent_did_not_give_the_helper_is_refused());
}

#[test]
fn every_failure_is_unavailable_serially() {
    serially(every_failure_is_unavailable());
}

#[test]
fn malformed_params_are_refused_without_asking_the_host_serially() {
    serially(malformed_params_are_refused_without_asking_the_host());
}

#[test]
fn no_log_line_carries_a_header_value_serially() {
    serially(no_log_line_carries_a_header_value());
}

/// The key rule accepts exactly Node's forms: the trimmed identity, else the path.
#[test]
fn the_key_is_the_trimmed_identity_else_the_path() {
    let mut padded = params();
    padded["workspace"]["workspaceIdentity"] = json!("  remote:ws-1 ");
    assert!(check(&padded).is_ok());
    let mut by_path = params();
    by_path["workspace"]
        .as_object_mut()
        .unwrap()
        .remove("workspaceIdentity");
    by_path["workspace"]["workspaceKey"] = json!("/w");
    assert!(check(&by_path).is_ok());
    // A blank identity counts as none, as in Node.
    by_path["workspace"]["workspaceIdentity"] = json!(" ");
    assert!(check(&by_path).is_err());
}
