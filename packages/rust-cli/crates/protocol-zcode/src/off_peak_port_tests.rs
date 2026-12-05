//! The off-peak requests: the owner session's workspace ref, the Host's error code and the reply check.
use std::sync::Arc;
use std::time::Duration;

use rust_cli_base::TaskScope;
use rust_cli_kernel_api::off_peak::OffPeakPort;
use rust_cli_kernel_api::testing::FixedClock;
use rust_cli_protocol_core::connection::{self, Options, Reply, Service};
use rust_cli_protocol_core::rpc::RpcError;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};

use super::*;

struct Nothing;

#[async_trait]
impl Service for Nothing {
    async fn request(&self, method: &str, _params: Value) -> Result<Reply, RpcError> {
        Err(RpcError::method_not_found(method))
    }
}

/// The agent end of a connection whose Host end the test drives line by line.
fn connected() -> (
    TaskScope,
    Arc<Context>,
    tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    tokio::io::DuplexStream,
) {
    let scope = TaskScope::root("test", |_| {});
    let (host_out, agent_in) = duplex(1 << 16);
    let (agent_out, host_in) = duplex(1 << 16);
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
    (scope, context, BufReader::new(host_in).lines(), host_out)
}

async fn next(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap_or_else(|_| panic!("no request"))
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("closed"));
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}"))
}

async fn answer(host_out: &mut tokio::io::DuplexStream, reply: Value) {
    let mut line = reply.to_string();
    line.push('\n');
    host_out
        .write_all(line.as_bytes())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test]
async fn a_request_carries_the_owner_session_s_workspace_and_checks_the_reply() {
    let (_scope, context, mut lines, mut host_out) = connected();
    let port = Arc::new(HostOffPeak::new(context.clone()));
    // A session that is not open here has no workspace: nothing is sent.
    context.off_peak.set_session_enabled("other", true);
    let unknown = port
        .request(&SessionId::new("other"), "offPeak/list", json!({}))
        .await;
    assert_eq!(
        unknown.err().map(|error| error.message),
        Some("Session workspace is unavailable".to_owned())
    );
    context.register("sess_1", "/w");
    context.off_peak.set_session_enabled("sess_1", true);

    let asking = {
        let port = port.clone();
        tokio::spawn(async move {
            port.request(&SessionId::new("sess_1"), "offPeak/list", json!({}))
                .await
        })
    };
    let asked = next(&mut lines).await;
    assert_eq!(asked["method"], "offPeak/list");
    assert_eq!(
        asked["params"],
        json!({"workspace": {"workspacePath": "/w", "workspaceKey": "/w"}})
    );
    answer(
        &mut host_out,
        json!({"jsonrpc": "2.0", "id": asked["id"], "result": {"tasks": []}}),
    )
    .await;
    let listed = asking.await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(listed.ok(), Some(json!({"tasks": []})));

    // The Host's error keeps its code.
    let asking = {
        let port = port.clone();
        tokio::spawn(async move {
            port.request(&SessionId::new("sess_1"), "offPeak/list", json!({}))
                .await
        })
    };
    let asked = next(&mut lines).await;
    answer(
        &mut host_out,
        json!({"jsonrpc": "2.0", "id": asked["id"], "error": {"code": -32603, "message": "store is locked"}}),
    )
    .await;
    let failed = asking.await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(failed.err().and_then(|error| error.code), Some(-32603));

    // A reply outside the method's schema is refused (`tasks` must be an array).
    let asking = {
        let port = port.clone();
        tokio::spawn(async move {
            port.request(&SessionId::new("sess_1"), "offPeak/list", json!({}))
                .await
        })
    };
    let asked = next(&mut lines).await;
    answer(
        &mut host_out,
        json!({"jsonrpc": "2.0", "id": asked["id"], "result": {"tasks": "none"}}),
    )
    .await;
    let refused = asking.await.unwrap_or_else(|e| panic!("{e}"));
    assert!(refused.is_err_and(|error| error.code.is_none()));
}

#[tokio::test]
async fn a_business_failure_of_create_is_a_reply_not_an_error() {
    let (_scope, context, mut lines, mut host_out) = connected();
    let port = Arc::new(HostOffPeak::new(context.clone()));
    context.register("sess_1", "/w");
    context.off_peak.set_session_enabled("sess_1", true);
    let asking = {
        let port = port.clone();
        tokio::spawn(async move {
            port.request(
                &SessionId::new("sess_1"),
                "offPeak/create",
                json!({"title": "t", "prompt": "p", "boundSessionId": "sess_1"}),
            )
            .await
        })
    };
    let asked = next(&mut lines).await;
    assert_eq!(asked["method"], "offPeak/create");
    assert_eq!(asked["params"]["boundSessionId"], "sess_1");
    answer(
        &mut host_out,
        json!({"jsonrpc": "2.0", "id": asked["id"], "result": {
            "ok": false, "failureStage": "ticket_request", "errorCategory": "quota_3103", "errorCode": "3103",
        }}),
    )
    .await;
    let reply = asking.await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        reply.ok().map(|reply| reply["errorCategory"].clone()),
        Some(json!("quota_3103"))
    );
}

#[tokio::test]
async fn only_the_off_peak_methods_with_a_reply_schema_are_sent() {
    let (_scope, context, _lines, _host_out) = connected();
    let port = HostOffPeak::new(context.clone());
    context.register("sess_1", "/w");
    context.off_peak.set_session_enabled("sess_1", true);
    let refused = port
        .request(&SessionId::new("sess_1"), "session/create", json!({}))
        .await;
    assert!(refused.is_err_and(|error| error.message.contains("is not an off-peak method")));
}

#[tokio::test]
async fn a_session_without_the_tools_enabled_sends_nothing() {
    let (_scope, context, mut lines, _host_out) = connected();
    let port = HostOffPeak::new(context.clone());
    context.register("sess_1", "/w");
    let refused = port
        .request(&SessionId::new("sess_1"), "offPeak/list", json!({}))
        .await;
    assert!(refused.is_err_and(|error| error.message.contains("not enabled")));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), lines.next_line())
            .await
            .is_err(),
        "nothing reaches the Host"
    );
}

/// Node `createProtocolOffPeakPort`: a session whose turn is an off-peak run (`activeOffPeakTaskId`) cannot create
/// another idle-time task. The port refuses before any request reaches the Host.
#[tokio::test]
async fn a_create_from_a_session_running_an_off_peak_run_is_refused_before_any_request() {
    let (_scope, context, mut lines, mut host_out) = connected();
    let port = Arc::new(HostOffPeak::new(context.clone()));
    context.register("sess_1", "/w");
    context.off_peak.set_session_enabled("sess_1", true);
    context
        .off_peak
        .start("sess_1", "exe_1", "oft_1", "tkt_1", "zai", "3105")
        .unwrap_or_else(|_| panic!("start"));
    let create = json!({"title": "t", "prompt": "p", "boundSessionId": "sess_1"});
    let refused = port
        .request(&SessionId::new("sess_1"), "offPeak/create", create.clone())
        .await;
    assert_eq!(
        refused.err().map(|error| error.message),
        Some("Cannot create an idle-time task while running an idle-time task.".to_owned())
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), lines.next_line())
            .await
            .is_err(),
        "nothing reaches the Host"
    );
    // The list is read-only and stays open (Node guards `create` only).
    let asking = {
        let port = port.clone();
        tokio::spawn(async move {
            port.request(&SessionId::new("sess_1"), "offPeak/list", json!({}))
                .await
        })
    };
    let asked = next(&mut lines).await;
    answer(
        &mut host_out,
        json!({"jsonrpc": "2.0", "id": asked["id"], "result": {"tasks": []}}),
    )
    .await;
    assert!(asking.await.unwrap_or_else(|e| panic!("{e}")).is_ok());
    // A finished run no longer blocks the session: the request goes out.
    context.off_peak.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"}),
    );
    let asking = {
        let port = port.clone();
        tokio::spawn(async move {
            port.request(&SessionId::new("sess_1"), "offPeak/create", create)
                .await
        })
    };
    assert_eq!(next(&mut lines).await["method"], "offPeak/create");
    drop(asking);
}

/// Node `retainTitleModelContext`: the title of the run's turn is bound to the run's model and a ticket that holds a round
/// until it is dropped, so the run stays open through the title request. Another execution, an unknown session, a
/// user-owned run and an ended run bind nothing.
#[tokio::test]
async fn a_title_binding_holds_a_round_until_it_is_dropped() {
    let (_scope, context, _lines, _host_out) = connected();
    let port = HostOffPeak::new(context.clone());
    let session = SessionId::new("sess_1");
    assert!(port.bind_title(&session, "exe_1").is_none(), "no run");
    let run_model = rust_cli_kernel_api::testing::selection();
    context
        .off_peak
        .admit(
            "sess_1",
            "cmd_1",
            crate::off_peak_control::PendingRun {
                session: "sess_1".to_owned(),
                execution_id: "exe_1".to_owned(),
                off_peak_task_id: "oft_1".to_owned(),
                ticket_id: "tkt_1".to_owned(),
                provider_id: "prov".to_owned(),
                provider_error_code: "3105".to_owned(),
                selection: Some(run_model.clone()),
                request_auth: None,
            },
        )
        .unwrap();
    context
        .off_peak
        .turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert!(port.bind_title(&session, "exe_2").is_none(), "another run");
    assert!(
        port.bind_title(&SessionId::new("sess_2"), "exe_1")
            .is_none(),
        "another session"
    );
    let binding = port.bind_title(&session, "exe_1").expect("an open run");
    assert_eq!(binding.selection, Some(run_model));
    assert_eq!(binding.ticket.0.acquire().await.unwrap().id, "tkt_1");
    // The turn ends and releases its own round; the title's round keeps the run open and the ticket valid.
    let _ = context.off_peak.turn_finished(
        "sess_1",
        "turn_1",
        &rust_cli_kernel_api::session_api::TurnOutcome::Success,
    );
    assert!(context.off_peak.has_open_run("sess_1"));
    assert!(matches!(
        context.off_peak.poll_ticket("sess_1", "exe_1"),
        crate::off_peak_control::Poll::Ready(_)
    ));
    drop(binding);
    // The round's release reads the work: none is left, so the run completes with the title.
    assert!(!context.off_peak.has_open_run("sess_1"), "completed");
    assert!(port.bind_title(&session, "exe_1").is_none(), "ended");
}

/// The Host port turns one controller snapshot into the child's execution, model and exact ticket source.
#[tokio::test]
async fn a_child_binding_carries_the_open_runs_model_and_ticket() {
    let (_scope, context, _lines, _host_out) = connected();
    let port = HostOffPeak::new(context.clone());
    let session = SessionId::new("sess_1");
    let run_model = rust_cli_kernel_api::testing::selection();
    context
        .off_peak
        .admit(
            "sess_1",
            "cmd_1",
            crate::off_peak_control::PendingRun {
                session: "sess_1".to_owned(),
                execution_id: "exe_1".to_owned(),
                off_peak_task_id: "oft_1".to_owned(),
                ticket_id: "tkt_1".to_owned(),
                provider_id: "prov".to_owned(),
                provider_error_code: "3105".to_owned(),
                selection: Some(run_model.clone()),
                request_auth: None,
            },
        )
        .unwrap();
    context
        .off_peak
        .turn_started("sess_1", "turn_1", Some("cmd_1"));
    let binding = port.child_binding(&session).expect("an open run");
    assert_eq!(binding.execution, "exe_1");
    assert_eq!(binding.selection, Some(run_model));
    assert_eq!(
        binding
            .ticket
            .expect("the run's ticket")
            .0
            .acquire()
            .await
            .unwrap()
            .id,
        "tkt_1"
    );
}

/// The port answers the probe from the run store: true only for an open run that holds a selection, and asking holds no
/// round (the run still completes at its main turn's end).
#[tokio::test]
async fn the_port_probe_answers_from_the_open_run() {
    let (_scope, context, _lines, _host_out) = connected();
    let port = HostOffPeak::new(context.clone());
    let session = SessionId::new("sess_1");
    assert!(!port.overrides_child_selection(&session), "no run");
    let run = |selection| crate::off_peak_control::PendingRun {
        session: "sess_1".to_owned(),
        execution_id: "exe_1".to_owned(),
        off_peak_task_id: "oft_1".to_owned(),
        ticket_id: "tkt_1".to_owned(),
        provider_id: "prov".to_owned(),
        provider_error_code: "3105".to_owned(),
        selection,
        request_auth: None,
    };
    context
        .off_peak
        .admit(
            "sess_1",
            "cmd_1",
            run(Some(rust_cli_kernel_api::testing::selection())),
        )
        .unwrap();
    context
        .off_peak
        .turn_started("sess_1", "turn_1", Some("cmd_1"));
    assert!(port.overrides_child_selection(&session));
    assert!(!port.overrides_child_selection(&SessionId::new("sess_2")));
    context.off_peak.control(
        "sess_1",
        &json!({"sessionId": "sess_1", "executionId": "exe_1", "action": "cancel"}),
    );
    assert!(!port.overrides_child_selection(&session), "cancelled");
}
