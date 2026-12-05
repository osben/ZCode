//! specs/fork-rust-tool-search-mode.md: a `DeferredToolCall` runs as its target, so the target's permission rules apply to it
//! exactly as to a direct call. LocalKernel with the Host's local mode, the real main loop and the real pipeline.

#[cfg(test)]
mod deferred_call_permissions {
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use futures_util::StreamExt;
    use rust_cli_agents::MemoryTaskLists;
    use rust_cli_kernel_api::env::{EnvPath, WorkspaceRef};
    use rust_cli_kernel_api::ids::{CommandId, EnvironmentId, SessionId};
    use rust_cli_kernel_api::permission::syntax::parse_rule;
    use rust_cli_kernel_api::permission::{
        PermissionMode, PermissionRules, RuleBehavior, RuleSource, SourcedRule,
    };
    use rust_cli_kernel_api::session_api::{
        Command, CommandEnvelope, CreateSession, Delivery, Kernel, KernelEvent, TurnOutcome,
    };
    use rust_cli_kernel_api::testing::{
        FixedClock, MemoryStore, ScriptedModel, SequentialIds, UnusedEnvironment, environments,
        selection, text_response, tool_use_response,
    };
    use rust_cli_kernel_api::tool_search_mode::{ToolSearchModeSource, ToolSearchModes};
    use rust_cli_prompts::models::HostToolSearchMode;
    use rust_cli_runtime::{
        CompactConfig, ContextConfig, Defaults, Extensions, LocalKernel, Ports, Surface,
    };
    use serde_json::{Value, json};

    struct HostLocal;

    #[async_trait]
    impl ToolSearchModeSource for HostLocal {
        async fn read(&self, _session: &SessionId) -> Result<HostToolSearchMode, String> {
            Ok(HostToolSearchMode::Local)
        }
    }

    fn deny(text: &str) -> PermissionRules {
        PermissionRules {
            rules: vec![SourcedRule {
                source: RuleSource::CliArg,
                behavior: RuleBehavior::Deny,
                rule: parse_rule(text),
            }],
            ..PermissionRules::default()
        }
    }

    /// The text of the tool result the model gets back for one scripted call, under a deny rule on `rule`.
    async fn result_of(call: (&str, Value), rule: &str) -> String {
        let model = Arc::new(ScriptedModel::new(vec![
            tool_use_response("toolu_1", call.0, &call.1),
            text_response(&["done"]),
        ]));
        let store = Arc::new(MemoryStore::default());
        let kernel = LocalKernel::with_extensions(
            Ports {
                model: model.clone(),
                environments: environments(Arc::new(UnusedEnvironment)),
                store: store.clone(),
                artifacts: store,
                clock: Arc::new(FixedClock(1_000)),
                ids: Arc::new(SequentialIds::default()),
            },
            Defaults {
                selection: selection().into(),
                mode: PermissionMode::DontAsk,
                max_turns: None,
                search_tools: false,
                task_tools: None,
                limits: Default::default(),
            },
            ContextConfig::new(Surface::Print),
            CompactConfig::default(),
            Arc::new(MemoryTaskLists::default()),
            Extensions {
                tool_search_modes: Some(Arc::new(ToolSearchModes::new(Arc::new(HostLocal)))),
                ..Extensions::none()
            },
        );
        kernel.replace_permission_rules(deny(rule));
        let id = kernel
            .create_session(CreateSession {
                id: None,
                workspace: WorkspaceRef {
                    environment: EnvironmentId::new("local"),
                    root: EnvPath::new("/Users/dev/work"),
                },
                selection: selection(),
                mode: PermissionMode::DontAsk,
                plan: false,
                incognito: None,
            })
            .await
            .unwrap();
        let session = kernel.open_session(&id).await.unwrap();
        let mut events = session.subscribe(Some(0));
        session
            .send(CommandEnvelope {
                id: CommandId::new("c1"),
                command: Command::Submit {
                    text: "go".to_owned(),
                    attachments: Vec::new(),
                    delivery: Delivery::Queue,
                },
            })
            .await;
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.next())
                .await
                .unwrap()
                .unwrap();
            if let KernelEvent::TurnFinished { outcome, .. } = event.event {
                assert_eq!(outcome, TurnOutcome::Success);
                break;
            }
        }
        let requests = model.requests();
        let last = requests[1].messages.last().unwrap();
        serde_json::to_string(&last.content).unwrap()
    }

    /// A parameterized deny rule on `WebFetch` is checked by the pipeline, not removed from the tool list. Through the
    /// wrapper the result is the same denial the direct call gets: the target's rules apply to the unwrapped call.
    #[tokio::test]
    async fn a_deny_rule_on_the_target_blocks_it_through_the_wrapper() {
        let input = json!({"url": "https://example.com/page", "prompt": "summarize"});
        let rule = "WebFetch(domain:example.com)";
        let direct = result_of(("WebFetch", input.clone()), rule).await;
        let wrapped = result_of(
            (
                "DeferredToolCall",
                json!({"name": "WebFetch", "input": input}),
            ),
            rule,
        )
        .await;
        assert!(
            direct.contains("denied") || direct.contains("Permission"),
            "the direct call is denied: {direct}"
        );
        assert_eq!(wrapped, direct, "the wrapper gets the direct call's result");
    }
}
