//! 模型目录与端点（docs/specs/rust-cli/platform.md §4）。
//!
//! 平台层（platform）解析 Provider 配置与账号，对内核与模型适配器只给出三样东西：
//!
//! - 可用模型目录（[`ModelCatalog`]，带版本的快照）；
//! - 默认模型选择（[`ModelCatalog::default`]）；
//! - 按 [`ModelSelection`] 解析出的端点与凭据（[`ModelEndpoint`]）。模型适配器每次请求取一次，
//!   官方账号模型因此每次请求都拿当前账号的凭据（每请求鉴权）。
//!
//! 端点带秘密值，只在进程内从平台层交给模型适配器，不落库、不跨执行环境，所以不实现 serde；
//! 目录是普通 DTO，可以序列化。

use async_trait::async_trait;
use rust_cli_base::secret::RedactedString;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{ModelConnection, ModelError, ModelSelection};

/// Provider 的线协议（Provider 配置的 `api.type`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireProtocol {
    #[serde(rename = "anthropic-messages")]
    AnthropicMessages,
    #[serde(rename = "openai-chat-completions")]
    OpenAiChatCompletions,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
}

impl WireProtocol {
    /// Provider 配置里的写法；不认识的类型返回 `None`。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "anthropic-messages" => Some(Self::AnthropicMessages),
            "openai-chat-completions" => Some(Self::OpenAiChatCompletions),
            "openai-responses" => Some(Self::OpenAiResponses),
            _ => None,
        }
    }
}

/// 请求的鉴权。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// 不发鉴权 header（本地网关等）。
    None,
    /// API key 或账号派生的令牌：Anthropic 发 `x-api-key`，OpenAI 两种协议发 `Authorization: Bearer`。
    ApiKey(RedactedString),
}

/// 一次请求的端点。
#[derive(Debug, Clone, PartialEq)]
pub struct ModelEndpoint {
    pub protocol: WireProtocol,
    /// Provider 配置的 `api.baseUrl`，原样给出；各协议在适配器里拼路径。
    pub base_url: String,
    /// 请求体里的 `model`（Provider 侧的模型 ID）。
    pub model: String,
    pub credential: Credential,
    /// Provider 配置的 `api.headers`。值可能含秘密，一律按秘密处理；同名时覆盖适配器自己的 header。
    pub headers: Vec<(String, RedactedString)>,
    /// Provider 的 option map 算出的 JSON merge patch（RFC 7396），按顺序合并进请求体
    /// （例如 thinking、`output_config.effort`、`max_tokens`）。
    pub body_patches: Vec<Value>,
    /// 这个模型的能力（平台层的生效配置；显式覆盖按内置规则，docs/specs/rust-cli/model.md §11）。适配器看其中的
    /// `supports_mid_conversation_system`（为假时把对话中间的 `role: system` 降级成 user 消息里的 `<system-reminder>`，
    /// 只对 Anthropic 协议有意义）与 `supports_image` / `supports_pdf`（为假时把请求里的图片、PDF 换成占位文字，§10.5）。
    /// F129（审查 E6）：以前是 5 个照抄的布尔。
    pub capabilities: ModelCapabilities,
    /// 凭据是每次请求现取的（官方账号模型）：服务端回 401 时，适配器带上这个端点再取一次（见
    /// [`EndpointQuery::rejected`]），换到新凭据后重发。
    pub renewable: bool,
    /// Fork: request bodies longer than this many bytes are sent gzip-compressed with `content-encoding: gzip`
    /// (ChatGPT Plan, specs/fork-rust-chatgpt-plan.md rule 14); `None` never compresses.
    pub compress_body_over: Option<usize>,
    /// Fork: whether the Anthropic adapter posts to `.../messages?beta=true`. False for an off-peak request (it posts to
    /// `.../messages` with no query, as Node; specs/fork-rust-automations.md). The platform decides, the adapter never
    /// edits the URL itself.
    pub anthropic_beta_query: bool,
}

/// 一次取端点的查询（F129，审查 K1：以前是 `endpoint → endpoint_with_output_limit → endpoint_in` 三层伸缩的方法，
/// 适配器只用最后一个）。
#[derive(Debug, Clone, Copy)]
pub struct EndpointQuery<'a> {
    pub selection: &'a ModelSelection,
    /// 上一次取到、刚被服务端拒绝（401）的端点：实现方不能再给出同一份缓存的凭据。
    pub rejected: Option<&'a ModelEndpoint>,
    /// 这次请求交给 Provider 补丁的输出上限（工作线 F95，docs/specs/rust-cli/model.md §9、platform.md §4）：有值时
    /// `maxOutputTokens` map 的输入再与它取小。固定端点没有补丁，不看它。
    pub output_limit: Option<u64>,
    /// 发这次请求的会话（缺口 G8，docs/specs/rust-cli/app-protocol.md §5.2；子代理是子会话）：前端提供的请求头来源
    /// （例如经宿主取账号凭据）按它找到会话与工作区；平台层自己算凭据时不用它。
    pub session: Option<&'a crate::ids::SessionId>,
    /// Fork: the off-peak ticket the request is sent on (specs/fork-rust-automations.md, slice 3 layer B). `Some` takes
    /// the ticket's credentials before the ordinary source; `None` is an ordinary request.
    pub ticket: Option<&'a crate::off_peak_ticket::TicketSource>,
}

impl<'a> EndpointQuery<'a> {
    /// 第一次取：没有被拒的端点、没有输出上限与会话。
    pub fn new(selection: &'a ModelSelection) -> Self {
        Self {
            selection,
            rejected: None,
            output_limit: None,
            session: None,
            ticket: None,
        }
    }
}

/// 按选择解析端点。实现方是平台层；测试与显式覆盖（`ZCODE_MODEL_BASE_URL` / `ZCODE_API_KEY`）
/// 用固定端点。
#[async_trait]
pub trait ModelEndpoints: Send + Sync {
    /// 这次请求的端点与凭据。选择不可用时返回 [`ModelError::Authentication`]（没有凭据）或
    /// [`ModelError::InvalidRequest`]（目录里没有这个模型）。
    async fn endpoint(&self, query: EndpointQuery<'_>) -> Result<ModelEndpoint, ModelError>;

    /// 这个选择的模型能力（Node 的生效模型配置，docs/specs/rust-cli/model.md §11，修复线 F23）。不取凭据；
    /// 答不出（没有这个模型、测试替身）时为 None。
    async fn capabilities(&self, _selection: &ModelSelection) -> Option<ModelCapabilities> {
        None
    }
}

/// 模型能力：Node 生效模型配置的 `properties`（docs/specs/rust-cli/model.md §11、platform.md §3.3，修复线 F23）。
/// 平台层按 Node 的规则算出，目录项与端点从同一份写。缺省值是内置配置第一条规则（`.*`）的值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCapabilities {
    /// `contextWindow`。
    pub context_window: u64,
    /// `supportsToolCall`。
    pub supports_tool_call: bool,
    /// `supportsNativeWebSearch`：WebSearch 是否发给模型（tools-more.md §5）。
    pub supports_native_web_search: bool,
    /// `supportsMidConversationSystem`：对话中间的 `role: system` 消息。
    pub supports_mid_conversation_system: bool,
    /// Fork: every user message and reminder is its own request message (no adjacent-user merge, no reminder fold into
    /// tool results). Node sets `requestCapabilities.foldRemindersIntoToolResults` only for Anthropic Messages, so this
    /// is true on the OpenAI-compatible protocols.
    pub separate_user_messages: bool,
    /// `supportsJsonSchemaOutput`。
    pub supports_json_schema_output: bool,
    /// `requiresMfjsToolSchema`。
    pub requires_mfjs_tool_schema: bool,
    /// `inputFormat.supportsImage` / `supportsPdf` / `supportsVideo` / `supportsAudio`。
    pub supports_image: bool,
    pub supports_pdf: bool,
    pub supports_video: bool,
    pub supports_audio: bool,
    /// 端点支持延迟加载工具（`defer_loading` 与 `tool_reference`），ToolSearch 因此用原生形式；为假时是本地形式（工作线
    /// F84，docs/specs/rust-cli/tools-more.md §3.2.2；F52 时为假就不开）。工作线 F89（用户决定：暂时不用原生）起平台层与
    /// 显式覆盖的能力规则总给假，只有 debug 构建读的测试声明把显式覆盖的端点设为真；F52 到 F84 是 z.ai / bigmodel.cn 域名下
    /// 的 Anthropic 端点为真。不是 Node 配置里的字段。
    pub supports_tool_search: bool,
    /// `optionSpecs.maxOutputTokens.max`：生效配置的输出上限（工作线 F93，docs/specs/rust-cli/model.md §11）；配置没给时为
    /// None。WebSearch 的旁路请求按它取 `min(4096, 输出上限)`（Node `model.optionSpecs.maxOutputTokens.max`）。与压缩用的
    /// [`TokenLimits::max_output_tokens`] 由平台层同一次解析写出，是同一个值。
    pub max_output_tokens: Option<u64>,
}

/// 能力里没有写窗口时的缺省上下文窗口（token）。
const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            context_window: DEFAULT_CONTEXT_WINDOW,
            supports_tool_call: true,
            supports_native_web_search: false,
            supports_mid_conversation_system: false,
            separate_user_messages: false,
            supports_json_schema_output: false,
            requires_mfjs_tool_schema: false,
            supports_image: false,
            supports_pdf: false,
            supports_video: false,
            supports_audio: false,
            supports_tool_search: false,
            max_output_tokens: None,
        }
    }
}

impl CatalogModel {
    /// Fork (9.67, closes 925): the level a request and the model picker use when none is chosen, Node's
    /// `reasoning.default ?? values.at(-1)`. `None` for a model without levels.
    pub fn default_level(&self) -> Option<String> {
        self.default_reasoning_level
            .clone()
            .or_else(|| self.reasoning_levels.last().cloned())
    }
}

/// 目录里的一个可选模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogModel {
    pub provider: String,
    pub provider_name: String,
    pub model: String,
    pub protocol: WireProtocol,
    /// 可选的推理档位（Provider 配置的 `optionSpecs.reasoningLevel.values`），按配置顺序。
    pub reasoning_levels: Vec<String>,
    /// Fork (9.65, closes 917): the configured default level (`optionSpecs.reasoningLevel.default`, one of
    /// `reasoning_levels`), `None` when the configuration names none. Node's default is this, else the last level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_level: Option<String>,
    pub context_window: u64,
    pub max_output_tokens: u64,
    /// 生效配置的能力（修复线 F23）；`context_window` 与上面的同名字段相同。
    #[serde(default)]
    pub capabilities: ModelCapabilities,
    /// 这一项的账号连接（Team Plan 的团队项目，工作线 F49）；没有时为 None。选中时 `connection.id` 进选择。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<CatalogConnection>,
    /// Fork: the host of the provider's base URL, without scheme, port, path or credentials (the
    /// `providerHostname` of the App's telemetry facts); None when the URL has no host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// Fork: the host of a base URL (`https://user@api.example.com:8443/v1` → `api.example.com`, an IPv6
/// literal keeps its brackets); None without one.
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if authority.starts_with('[') {
        authority.split_inclusive(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// 目录项的账号连接（docs/specs/rust-cli/platform.md §9.3）：连接本身与显示用的两个名字，前端按界面语言拼说明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogConnection {
    pub id: ModelConnection,
    /// 账号体系的显示名：`Z.AI` / `BigModel`。
    pub vendor: String,
    /// 团队显示名（App `formatTeamPlanDisplayName`：组织名）。
    pub name: String,
}

/// 带版本的模型目录。配置或账号变化后版本加一。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub revision: u64,
    pub models: Vec<CatalogModel>,
    /// 新会话默认使用的模型；目录为空时没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ModelSelection>,
}

/// 向账号模型每请求鉴权的外部来源要凭据的一次请求（缺口 G8，docs/specs/rust-cli/app-protocol.md §5.2、platform.md §5.3）。
/// 平台层缺省自己算账号凭据；组装根可以注入一个来源（[`HeaderSource`]），之后账号模型的凭据与请求头都向它要（例如由宿主
/// 按它的账号状态给出），API key 的 provider 不受影响。来源的形状与前端无关：只认模型选择、账号的类别与模式、发请求的会话
/// 与被拒的凭据。F129（审查 E7）：从 platform 移来，App 协议的实现因此不依赖 platform。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderRequest {
    /// 这次模型请求的选择。
    pub selection: ModelSelection,
    /// Fork: which account kind asks (specs/fork-rust-chatgpt-plan.md rule 7). The platform decides it from the
    /// provider's `access`, so the source never re-derives it from the provider id.
    pub access: HeaderAccess,
    /// 发请求的会话（[`EndpointQuery::session`]）；没有时来源可以拒绝。
    pub session: Option<crate::ids::SessionId>,
    /// 刚被模型服务拒绝（401）的凭据的 sha256（小写十六进制）；第一次请求为 None。
    pub rejected_fingerprint: Option<String>,
    /// Fork (specs/fork-rust-automations.md, off-peak renewal): the `accountScope` the answer must belong to (Node
    /// `expectedAccountScope`). The Host refuses to answer for another account; the caller still checks the answer's
    /// [`SuppliedAuth::account_scope`].
    pub expected_account_scope: Option<String>,
}

/// Fork: the account kind of a [`HeaderRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderAccess {
    /// A zhipu account provider: 账号的类别与模式（Provider 配置的 `access.accountType` / `access.mode`）。
    Zhipu { account_type: String, mode: String },
    /// A ChatGPT Plan account entry (`access.type: "chatgpt-account"`): routed by provider id, no zhipu access.
    ChatGptPlan,
}

/// 来源给出的凭据：key 写进 `Authorization: Bearer`（Anthropic 协议）或适配器的鉴权位置；`headers` 原样加在请求上。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SuppliedAuth {
    pub api_key: Option<RedactedString>,
    pub headers: Vec<(String, RedactedString)>,
    /// Fork: the login scope the credentials belong to (Node `ModelRequestAuth.accountScope`). A renewal's scope pins the
    /// account whose short-lived token every attempt of the run refreshes.
    pub account_scope: Option<String>,
}

/// 账号模型每请求鉴权的来源。
#[async_trait]
pub trait HeaderSource: Send + Sync {
    /// 这次请求的凭据。拿不到时返回 [`ModelError::Authentication`]（文字给用户看）。
    async fn request_auth(&self, request: HeaderRequest) -> Result<SuppliedAuth, ModelError>;
}

/// 凭据加解密的失败（specs/fork-rust-credential-cipher.md）。每个变体只带静态原因，不带值、密钥或 Host 的消息。
/// `Unavailable` 不是登录失效：调用方不能清除令牌、不能报 `login_required`、不能写凭据文件。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CipherError {
    /// 解密失败（原因文案与 Node 相同前缀：`凭据解密失败：<原因>`）。
    #[error("凭据解密失败：{reason}")]
    Decrypt { reason: &'static str },
    #[error("无法加密凭据：{reason}")]
    Encrypt { reason: &'static str },
    /// 系统凭据存储不可用（Host 或 Main 的密钥库、传输失败、超时、回复不合法）。
    #[error("凭据存储不可用：{reason}")]
    Unavailable { reason: &'static str },
}

/// 凭据的加解密端口。standalone 用本地 v1 编解码；桌面（app-server）用 Host 委托 Main 的密钥库（Main 持有密钥）。
#[async_trait]
pub trait CredentialCipher: Send + Sync {
    /// 明文加密成存入 `credentials.json` 的值。
    async fn encrypt(&self, plaintext: &str) -> Result<String, CipherError>;
    /// 存储值解密成明文；没有加密前缀的旧值原样返回（Node 相同）。
    async fn decrypt(&self, value: &str) -> Result<String, CipherError>;
}

/// 读取模型目录。
#[async_trait]
pub trait ModelDirectory: Send + Sync {
    /// 当前的目录快照（实现方在这里发现配置文件的变化）。
    async fn catalog(&self) -> ModelCatalog;
}

/// Node `AUXILIARY_MAX_OUTPUT_TOKENS`.
const AUXILIARY_MAX_OUTPUT_TOKENS: u64 = 5_000;

/// Node `auxiliaryModelOptions` (`core/src/model/auxiliary-model-options.ts`): the lowest reasoning level of the catalog card
/// (its first) and the output limit `min(5000, the card's)`. A model the catalog does not list keeps its selection and 5000.
pub async fn auxiliary_selection(
    directory: Option<&dyn ModelDirectory>,
    mut selection: ModelSelection,
) -> (ModelSelection, u32) {
    let mut max_tokens = AUXILIARY_MAX_OUTPUT_TOKENS;
    if let Some(directory) = directory {
        let catalog = directory.catalog().await;
        let card = catalog
            .models
            .iter()
            .find(|card| card.provider == selection.provider && card.model == selection.model);
        if let Some(card) = card {
            if let Some(level) = card.reasoning_levels.first() {
                selection.reasoning = Some(level.clone());
            }
            if card.max_output_tokens > 0 {
                max_tokens = max_tokens.min(card.max_output_tokens);
            }
        }
    }
    (selection, u32::try_from(max_tokens).unwrap_or(u32::MAX))
}

/// Fork (9.63): the model directory the workflow tools and the run service resolve model names against (Node
/// `ModelCatalogPort`), set once the composition has opened the platform. Unset means the host has no catalog: the
/// tools refuse `subagent_model` and the models a script names, as Node does without a port.
#[derive(Default)]
pub struct LateModelDirectory {
    directory: std::sync::OnceLock<std::sync::Arc<dyn ModelDirectory>>,
}

impl LateModelDirectory {
    /// Sets the directory. A second set is refused and keeps the first.
    pub fn set(&self, directory: std::sync::Arc<dyn ModelDirectory>) -> bool {
        self.directory.set(directory).is_ok()
    }

    /// The directory, when it is set.
    pub fn get(&self) -> Option<std::sync::Arc<dyn ModelDirectory>> {
        self.directory.get().cloned()
    }
}

/// 压缩用的模型上限（修复线 F61，docs/specs/rust-cli/compact.md §2）：生效配置的 `contextWindow` 与
/// `optionSpecs.maxOutputTokens.max`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenLimits {
    pub context_window: u64,
    /// 配置没给 max 时为 None（显式覆盖的规则里可能没有），压缩的输出上限按卡片回退。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}

/// 同步的模型上限查询（修复线 F61，README §6 规则 7 的例外）：只读已经发布的快照，不做 IO、不等。压缩的四处判定
/// （`Compactor` 的同步方法拿不到异步的目录）与 `/context` 只用它。答不出（没有这个模型）时为 None。
pub trait ModelLimits: Send + Sync {
    fn limits(&self, selection: &ModelSelection) -> Option<TokenLimits>;
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "provider_auxiliary_tests.rs"]
mod auxiliary_tests;
