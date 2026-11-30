//! Fork: the command endpoint env of a session (specs/fork-rust-official-auth-plugins.md, E1). Fake tokens only.

use super::*;
use crate::fork::node_helper::endpoint::{ENDPOINT_ENV, ENDPOINT_TOKEN_ENV, parse_env};

fn workspace() -> Value {
    json!({"workspacePath": "/w", "workspaceIdentity": "remote:ws-1"})
}

/// A helper whose endpoint hands out `FAKE-<session>-<n>` tokens, `n` counting its asks.
fn endpoint_helper() -> Arc<Behaviour> {
    let asked = Arc::new(AtomicUsize::new(0));
    behaviour(move |_, method, params| match method {
        "helper/officialEndpoint/env" => {
            let n = asked.fetch_add(1, Ordering::SeqCst) + 1;
            Act::Reply {
                notes: Vec::new(),
                result: json!({"env": {
                    "ZCODE_OFFICIAL_ENDPOINT": "/tmp/zcode-official-fake/endpoint.sock",
                    "ZCODE_OFFICIAL_ENDPOINT_TOKEN": format!("FAKE-{}-{n}", params["sessionId"].as_str().unwrap_or("")),
                }}),
            }
        }
        _ => Act::Notify(Vec::new()),
    })
}

#[tokio::test]
async fn a_session_gets_its_endpoint_env_once_per_helper_process() {
    let rig = rig(fake(&["plugins/list"], endpoint_helper()), timing());
    let first = rig
        .helper
        .official_endpoint_env("s-a", &workspace())
        .await
        .expect("the helper answers");
    assert_eq!(
        first[ENDPOINT_ENV],
        "/tmp/zcode-official-fake/endpoint.sock"
    );
    assert_eq!(first[ENDPOINT_TOKEN_ENV], "FAKE-s-a-1");
    // Cached: the same pair, no second ask.
    assert_eq!(
        rig.helper.official_endpoint_env("s-a", &workspace()).await,
        Some(first)
    );
    let other = rig
        .helper
        .official_endpoint_env("s-b", &workspace())
        .await
        .expect("the helper answers");
    assert_eq!(other[ENDPOINT_TOKEN_ENV], "FAKE-s-b-2");
    let asked = received(&rig.fake, "helper/officialEndpoint/env");
    assert_eq!(asked.len(), 2);
    assert_eq!(
        asked[0],
        json!({"sessionId": "s-a", "workspace": workspace()})
    );
    // The workspace Rust names becomes one the official-auth relay forwards.
    assert!(rig.helper.workspace_known("remote:ws-1"));
    assert!(!rig.helper.workspace_known("/w"));
}

#[tokio::test]
async fn a_release_tells_the_helper_and_the_next_ask_gets_a_new_pair() {
    let rig = rig(fake(&["plugins/list"], endpoint_helper()), timing());
    rig.helper
        .official_endpoint_env("s-a", &workspace())
        .await
        .unwrap();
    rig.helper.official_endpoint_release("s-a").await;
    // A second release has nothing to forget and sends nothing.
    rig.helper.official_endpoint_release("s-a").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        received(&rig.fake, "helper/officialEndpoint/release"),
        [json!({"sessionId": "s-a"})]
    );
    let again = rig
        .helper
        .official_endpoint_env("s-a", &workspace())
        .await
        .unwrap();
    assert_eq!(again[ENDPOINT_TOKEN_ENV], "FAKE-s-a-2");
}

/// A release starts no helper: a helper that is not running has nothing to forget.
#[tokio::test]
async fn a_release_without_a_running_helper_starts_none() {
    let rig = rig(fake(&["plugins/list"], endpoint_helper()), timing());
    rig.helper.official_endpoint_release("s-a").await;
    assert_eq!(rig.fake.launches.load(Ordering::SeqCst), 0);
}

/// Only the two endpoint variables are taken from the helper, with non-empty string values.
#[test]
fn the_helper_cannot_put_other_variables_in_a_command_env() {
    let good = json!({"env": {ENDPOINT_ENV: "/s", ENDPOINT_TOKEN_ENV: "t"}});
    assert_eq!(parse_env(&good).map(|env| env.len()), Some(2));
    for bad in [
        json!({}),
        json!({"env": []}),
        json!({"env": {ENDPOINT_ENV: "/s"}}),
        json!({"env": {ENDPOINT_ENV: "/s", ENDPOINT_TOKEN_ENV: ""}}),
        json!({"env": {ENDPOINT_ENV: "/s", ENDPOINT_TOKEN_ENV: 1}}),
        json!({"env": {ENDPOINT_ENV: "/s", ENDPOINT_TOKEN_ENV: "t", "LD_PRELOAD": "/evil"}}),
        json!({"env": {ENDPOINT_ENV: "/s", "PATH": "/evil"}}),
    ] {
        assert_eq!(parse_env(&bad), None, "{bad}");
    }
}

#[tokio::test]
async fn a_refused_ask_is_no_env() {
    let refused = behaviour(|_, method, _| match method {
        "helper/officialEndpoint/env" => {
            Act::Fail(RpcError::invalid_params("workspace is required"))
        }
        _ => Act::Notify(Vec::new()),
    });
    let rig = rig(fake(&["plugins/list"], refused), timing());
    assert_eq!(
        rig.helper.official_endpoint_env("s-a", &workspace()).await,
        None
    );
    // Nothing is cached for a failed ask.
    assert_eq!(
        rig.helper.official_endpoint_env("s-a", &workspace()).await,
        None
    );
    assert_eq!(received(&rig.fake, "helper/officialEndpoint/env").len(), 2);
}

fn site_catalog() -> HelperCatalog {
    let mut catalog = HelperCatalog::default();
    catalog.admit(
        "zcode-site@zcode-plugins-official",
        vec!["plugin:zcode-site:sites".to_owned()],
    );
    catalog
}

/// The helper is asked only for a session whose OWN workspace catalog has the zcode-site server helper-hosted. The
/// process-wide catalog (a fallback for the helper's other uses) never decides it: a session of a workspace that did not
/// enable the plugin gets no bearer because another workspace did.
#[tokio::test]
async fn only_a_session_with_the_site_plugin_in_its_own_catalog_wants_the_endpoint() {
    let rig = rig(fake(&["plugins/list"], endpoint_helper()), timing());
    assert!(!rig.helper.official_endpoint_wanted("s-a"));
    rig.helper.set_catalog(site_catalog());
    assert!(
        !rig.helper.official_endpoint_wanted("s-a"),
        "the process catalog does not decide"
    );
    rig.helper
        .set_catalog_resolver(Arc::new(|session: &str| match session {
            "s-a" => Some(Arc::new(site_catalog())),
            "s-b" => Some(Arc::new(HelperCatalog::default())),
            _ => None,
        }));
    assert!(rig.helper.official_endpoint_wanted("s-a"));
    assert!(!rig.helper.official_endpoint_wanted("s-b"));
    assert!(!rig.helper.official_endpoint_wanted("s-unknown"));
    assert_eq!(rig.fake.launches.load(Ordering::SeqCst), 0);
}

/// Answers the session's workspace only; the rest of the helper's requests are not asked here.
struct Workspaces;

#[async_trait::async_trait]
impl crate::fork::node_helper::HelperRequests for Workspaces {
    async fn authorize_app_tool(
        &self,
        _params: Value,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found("helper/authorizeAppTool"))
    }

    async fn sample_model(
        &self,
        _params: Value,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found("helper/sampleModel"))
    }

    fn session_delta(&self, _session: &str, _delta: Value) {}

    async fn session_workspace(&self, _session: &str) -> Option<Value> {
        Some(workspace())
    }
}

/// The Bash tool's source: a session with the site plugin gets the pair in its store row's workspace, one without
/// gets nothing and starts no helper.
#[tokio::test]
async fn the_command_source_asks_in_the_sessions_workspace_only_for_the_site_plugin() {
    use rust_cli_kernel_api::ids::SessionId;
    use rust_cli_kernel_api::machine::SessionCommandEnv;

    let rig = rig(fake(&["plugins/list"], endpoint_helper()), timing());
    let answers = Arc::new(Workspaces);
    let weak: std::sync::Weak<dyn crate::fork::node_helper::HelperRequests> =
        Arc::downgrade(&answers) as _;
    rig.helper.set_requests(weak);
    let session = SessionId::new("s-a");
    assert_eq!(rig.helper.env_for(&session).await, None);
    assert_eq!(rig.fake.launches.load(Ordering::SeqCst), 0);
    rig.helper
        .set_catalog_resolver(Arc::new(|_: &str| Some(Arc::new(site_catalog()))));
    let env = rig.helper.env_for(&session).await.expect("the pair");
    assert_eq!(env[ENDPOINT_TOKEN_ENV], "FAKE-s-a-1");
    assert_eq!(
        received(&rig.fake, "helper/officialEndpoint/env"),
        [json!({"sessionId": "s-a", "workspace": workspace()})]
    );
    rig.helper.release(&session).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        received(&rig.fake, "helper/officialEndpoint/release").len(),
        1
    );
}

/// A release that arrives while the env request is still with the helper wins: the late answer is released at once and
/// never cached, so the helper does not keep a token for a closed session.
#[tokio::test]
async fn a_release_during_the_ask_wins_over_the_late_answer() {
    let behaviour = behaviour(|_, method, params| match method {
        "helper/officialEndpoint/env" => Act::Delay {
            after: Duration::from_millis(300),
            result: json!({"env": {
                "ZCODE_OFFICIAL_ENDPOINT": "/tmp/zcode-official-fake/endpoint.sock",
                "ZCODE_OFFICIAL_ENDPOINT_TOKEN": format!("FAKE-{}", params["sessionId"].as_str().unwrap_or("")),
            }}),
        },
        _ => Act::Notify(Vec::new()),
    });
    let rig = rig(fake(&["plugins/list"], behaviour), timing());
    let asking = {
        let helper = rig.helper.clone();
        tokio::spawn(async move { helper.official_endpoint_env("s-a", &workspace()).await })
    };
    while received(&rig.fake, "helper/officialEndpoint/env").is_empty() {
        tokio::task::yield_now().await;
    }
    rig.helper.official_endpoint_release("s-a").await;
    assert_eq!(
        asking.await.unwrap(),
        None,
        "the closed session gets no env"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        received(&rig.fake, "helper/officialEndpoint/release"),
        [json!({"sessionId": "s-a"})],
        "the token the helper issued is released at once"
    );
    // Nothing was cached, and nothing is left pending.
    assert!(rig.helper.endpoint_env.lock().unwrap().is_empty());
    assert!(rig.helper.endpoint_pending.lock().unwrap().is_empty());
}
