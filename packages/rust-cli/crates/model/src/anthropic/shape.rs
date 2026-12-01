//! Rewrites Anthropic requests according to the endpoint profile.
//!
//! Query and context produce the first-party shape. Official endpoints send it unchanged; other
//! Anthropic-compatible endpoints preserve Node's system block boundaries, remove `scope`, and
//! drop first-party-only fields.

use rust_cli_kernel_api::model::ModelRequest;

use crate::profiles::{Profile, SystemShape};

/// 编码前按方案改写请求。
pub(crate) fn apply(request: &mut ModelRequest, profile: &Profile) {
    if profile.system == SystemShape::ThirdParty {
        drop_cache_scope(request);
    }
    if !profile.first_party_extras {
        drop_first_party_extras(request);
    }
}

/// 去掉请求里全部缓存断点的 `scope`（system、tools、消息块），其余缓存字段不变。
///
/// 修 bug（修复线 F23 救急）：以前所有 Anthropic 协议端点都写静态段的 `scope: global`，经网关转到 Bedrock 时整个
/// 请求被拒（`system.1.cache_control.ephemeral.scope: Extra inputs are not permitted`）。只应在第一方 base URL
/// 上写 `scope`；这里对第三方形状在编码前去掉，`prompt-caching-scope` beta 随之不发。
pub(crate) fn drop_cache_scope(request: &mut ModelRequest) {
    let system = request
        .system
        .iter_mut()
        .map(|block| &mut block.cache_control);
    let tools = request.tools.iter_mut().map(|tool| &mut tool.cache_control);
    let messages = request
        .messages
        .iter_mut()
        .flat_map(|message| message.content.iter_mut())
        .map(|content| &mut content.cache_control);
    for cache in system.chain(tools).chain(messages).flatten() {
        cache.scope = None;
    }
}

/// 去掉 query 按模型卡片写的卡片字段：`thinking`、`effort`、`context_management`、消息级的每轮 effort；调用方
/// 显式给的 beta 也不发。推理字段由配置的 option map 补丁写（model.md §9），`diagnostics` 由编码器按方案不写。
fn drop_first_party_extras(request: &mut ModelRequest) {
    request.thinking = None;
    request.options.effort = None;
    request.options.context_edits.clear();
    request.betas.clear();
    for message in &mut request.messages {
        message.output_config = None;
    }
}

#[cfg(test)]
#[path = "shape_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "parity")]
#[rustfmt::skip]
#[path = "shape_parity_tests.rs"]
mod parity_tests;
