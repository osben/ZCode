//! Request-profile rewrites: third-party system cache scope and first-party-only fields.

use rust_cli_base::{hosts, models};
use rust_cli_kernel_api::model::{
    CacheControl, ContextEdit, ModelRequest, SystemBlock, ThinkingConfig, TurnOutputConfig,
};
use rust_cli_kernel_api::provider::WireProtocol;

use super::*;
use crate::profiles::select;
use crate::wire::tests::request;

fn block(text: &str, cache_control: Option<CacheControl>) -> SystemBlock {
    SystemBlock {
        text: text.to_owned(),
        cache_control,
    }
}

fn ephemeral() -> Option<CacheControl> {
    Some(CacheControl {
        kind: "ephemeral".to_owned(),
        ttl: None,
        scope: None,
    })
}

/// Main-thread first-party system blocks: uncached identity, globally cached static text, session text.
fn first_party() -> Vec<SystemBlock> {
    let global = CacheControl {
        kind: "ephemeral".to_owned(),
        ttl: None,
        scope: Some("global".to_owned()),
    };
    vec![
        block("identity", None),
        block("static", Some(global)),
        block("session", ephemeral()),
    ]
}

/// Third-party shape: preserve Node's three blocks and remove only the static block's global scope.
fn third_party() -> Vec<SystemBlock> {
    vec![
        block("identity", None),
        block("static", ephemeral()),
        block("session", ephemeral()),
    ]
}

/// 卡片模型的主循环请求：卡片字段齐全。
fn carded() -> ModelRequest {
    let mut request = request(vec![rust_cli_kernel_api::model::ApiMessage {
        role: rust_cli_kernel_api::model::ApiRole::User,
        content: Vec::new(),
        output_config: None,
    }]);
    request.system = first_party();
    request.thinking = Some(ThinkingConfig::Adaptive {
        display: Some("updates".to_owned()),
    });
    request.options.effort = Some("medium".to_owned());
    request.options.context_edits = vec![ContextEdit::ClearThinking {
        keep: "all".to_owned(),
    }];
    request.messages[0].output_config = Some(TurnOutputConfig {
        effort: Some("medium".to_owned()),
    });
    request.betas = vec!["context-1m-2025-08-07".to_owned()];
    request
}

#[test]
fn official_endpoints_keep_the_first_party_extras() {
    for (base_url, model) in [
        (hosts::ANTHROPIC_API, models::OPUS_5_5),
        (hosts::ZAI_ANTHROPIC, models::GLM_5_1),
        (hosts::DEEPSEEK_ANTHROPIC, models::DEEPSEEK_V4_PRO),
    ] {
        let mut request = carded();
        apply(
            &mut request,
            select(WireProtocol::AnthropicMessages, base_url, model),
        );
        assert_eq!(request, carded(), "{base_url}");
    }
}

/// Other Anthropic-compatible endpoints preserve Node's system blocks, remove `scope`, and drop
/// card-only thinking, effort, context management, per-turn effort, and explicit beta fields.
#[test]
fn other_gateways_get_the_node_shape() {
    let mut request = carded();
    apply(
        &mut request,
        select(
            WireProtocol::AnthropicMessages,
            "https://gw.example.com",
            models::GLM_5_3,
        ),
    );
    assert_eq!(request.system, third_party());
    assert_eq!(
        request
            .system
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>(),
        ["identity", "static", "session"]
    );
    assert_eq!(request.system[0].cache_control, None);
    assert_eq!(request.thinking, None);
    assert_eq!(request.options.effort, None);
    assert!(request.options.context_edits.is_empty());
    assert!(request.betas.is_empty());
    assert!(request.messages.iter().all(|m| m.output_config.is_none()));
    let mut expected = carded();
    expected.system = request.system.clone();
    expected.thinking = None;
    expected.options.effort = None;
    expected.options.context_edits.clear();
    expected.betas.clear();
    expected.messages[0].output_config = None;
    assert_eq!(request, expected);
}
