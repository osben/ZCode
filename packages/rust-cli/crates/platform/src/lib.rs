//! 平台能力：Provider registry、账号、设置、每次请求的鉴权（docs/specs/rust-cli/platform.md）。
//!
//! 对内核与模型适配器只暴露 kernel-api 的三个端口：
//!
//! - [`ModelDirectory`]：可用模型目录与默认选择（带版本的快照）；
//! - [`ModelEndpoints`]：按 `ModelSelection` 解析出的端点与凭据。官方账号模型每次请求都从
//!   `credentials.json` 取当前凭据（每请求鉴权；OAuth 登录换短期项目令牌）；
//! - [`ModelLimits`]：压缩用的窗口与输出上限，同步读已发布的快照（修复线 F61）。
//!
//! 另给入口登录与退出（[`Platform::begin_login`]、[`Platform::configure_api_key`]、[`Platform::logout`]）。
//!
//! Provider 配置的格式与语义复制自 Host（`apps/zcode-host/crates/providers`）与 Node 独立 CLI，读写同一份
//! `~/.zcode/v2`；文件经 `rust-cli-fs`（写入持与 Node 同形的目录锁），网络经 `rust-cli-net`，路径由
//! `StoragePaths` 解析，不读进程环境（入口读好后传入）。

mod account;
mod auth;
mod chatgpt;
mod consts;
mod credentials;
#[cfg(test)]
mod fake_server_tests;
pub mod ids;
pub mod local;
mod login;
mod mcp_oauth;
mod option_map;
mod personal;
mod providers;
mod system_cipher;
mod team;
#[cfg(test)]
mod test_support;
mod token;
/// 套餐用量（Puffin `/usage`，platform.md §11）。
pub mod usage;

use std::sync::Arc;

use async_trait::async_trait;
use rust_cli_base::secret::RedactedString;
use rust_cli_kernel_api::clock::Clock;
use rust_cli_kernel_api::model::{ModelError, ModelSelection};
use rust_cli_kernel_api::provider::{
    Credential, EndpointQuery, HeaderAccess, HeaderRequest, HeaderSource, ModelCapabilities,
    ModelCatalog, ModelDirectory, ModelEndpoint, ModelEndpoints, ModelLimits, TokenLimits,
    WireProtocol,
};
use rust_cli_net::Egress;
use rust_cli_net::header;
use rust_cli_paths::{StoragePath, StoragePaths};

pub use credentials::{CredentialError, CredentialSecret, LocalCipher};
pub use login::{LoginError, LoginOutcome, PendingLogin, SetupOutcome};
/// Node 的平台名（定义在 base，F55）；入口经 platform 取用，路径不变。
pub use rust_cli_base::js::node_platform;
pub use rust_cli_kernel_api::provider::{CipherError, CredentialCipher};
pub use system_cipher::{
    KeyStore, KeyStoreError, SYSTEM_SERVICE, SystemCipher, SystemCipherInputs,
};
pub use token::{AccountOrigins, TokenError};

use crate::auth::AccountAuth;
use crate::credentials::CredentialStore;
use crate::local::Settings;
pub use crate::providers::catalog::ListedModel;
use crate::providers::catalog::{Access, Template};
pub use crate::providers::site::SiteRules;
use crate::providers::{Plans, Registry};
use crate::token::ProjectTokens;

/// 账号服务要用的出口、时钟与地址（入口组装）。
#[derive(Clone)]
pub struct AccountServices {
    pub egress: Arc<Egress>,
    pub clock: Arc<dyn Clock>,
    pub origins: AccountOrigins,
}

/// 把模型与档位存成新会话的缺省（`/effort`，docs/specs/rust-cli/tui-manage.md §2.2）：写个人 Provider 配置
/// `provider_config.json` 的 `defaultModelSelection`（与 Node `saveConfiguredDefault` 同一个文件与字段）。
pub async fn save_default_model(
    paths: &StoragePaths,
    selection: &ModelSelection,
) -> Result<String, String> {
    login::save_default_model((&paths.provider_config(), &paths.cli_config()), selection).await
}

/// 平台层的组装。
pub struct Platform {
    registry: Registry,
    credentials: CredentialStore,
    auth: AccountAuth,
    settings: Settings,
    services: AccountServices,
    personal_config: StoragePath,
    /// 旧 CLI 用户文件 `~/.zcode/cli/config.json`：个人配置不存在时 Node 从它导入（修复线 F2）。
    legacy_config: StoragePath,
    /// `ZCODE_MAX_OUTPUT_TOKENS`（cli-args.md §9.1，修复线 F42）：`maxOutputTokens.map` 取它与配置的较小值。
    max_output_tokens: Option<u64>,
    /// 注入的账号凭据来源（缺口 G8）：有时账号模型的凭据向它要，没有时自己算（TUI、`-p`）。
    header_source: Option<Arc<dyn HeaderSource>>,
}

impl Platform {
    /// `paths` 已按入口读到的 `ZCODE_DATA_BASE_DIR`、`ZCODE_BUILTIN_PROVIDER_CONFIG_FILE` 调整过；`secret` 是
    /// 凭据密钥的材料；`services` 给账号服务（项目令牌、登录）用。
    pub fn new(paths: &StoragePaths, secret: &CredentialSecret, services: AccountServices) -> Self {
        Self::with_cipher(paths, Arc::new(LocalCipher::new(secret)), services)
    }

    /// 同 [`Self::new`]，但凭据的加解密走注入的 cipher（桌面 app-server：Host 委托 Main 的密钥库，specs/fork-rust-credential-cipher.md）。
    pub fn with_cipher(
        paths: &StoragePaths,
        cipher: Arc<dyn CredentialCipher>,
        services: AccountServices,
    ) -> Self {
        let credentials = CredentialStore::with_cipher(paths.credentials(), cipher);
        // 项目令牌的缓存由个人订阅查询与请求期共用（F50）：取目录时换到的令牌，第一次请求直接用。
        let tokens = Arc::new(ProjectTokens::new(
            services.egress.clone(),
            services.clock.clone(),
            services.origins.clone(),
        ));
        let settings = Settings::new(paths.settings().clone());
        let plans = Plans {
            personal: Arc::new(personal::PersonalPlans::new(
                services.egress.clone(),
                services.origins.clone(),
                tokens.clone(),
                credentials.clone(),
            )),
            teams: Arc::new(team::TeamPlans::new(
                services.egress.clone(),
                services.origins.clone(),
            )),
        };
        Self {
            registry: Registry::new(
                paths.builtin_provider_config().cloned(),
                paths.provider_config(),
                credentials.clone(),
                plans,
            ),
            auth: AccountAuth::new(credentials.clone(), tokens),
            credentials,
            settings,
            services,
            personal_config: paths.provider_config(),
            legacy_config: paths.cli_config(),
            max_output_tokens: None,
            header_source: None,
        }
    }

    /// 注入账号模型每请求鉴权的来源（缺口 G8，app-protocol.md §5.2）：之后账号模型的凭据与请求头都向它要；
    /// API key 的 provider 不变。
    #[must_use]
    pub fn with_header_source(mut self, source: Arc<dyn HeaderSource>) -> Self {
        self.header_source = Some(source);
        self
    }

    /// 入口读到的 `ZCODE_MAX_OUTPUT_TOKENS`（cli-args.md §9.1，修复线 F42）：每个模型的 `maxOutputTokens.map` 用
    /// min(配置的 max, 它) 求值（model.md §9）。
    #[must_use]
    pub fn with_max_output_tokens(mut self, limit: Option<u32>) -> Self {
        self.max_output_tokens = limit.map(u64::from);
        self
    }

    /// 个人 Provider 配置 `defaultModelSelection` 的模型 ID（与 Node 同一个文件与字段，经同一次解析）：显式覆盖
    /// （`ZCODE_API_KEY`）没给模型时用它（model.md §6，用户决定 2026-10-20，修复线 F42）。
    pub async fn configured_default_model(&self) -> Option<String> {
        self.registry
            .current()
            .await
            .snapshot
            .configured_model
            .clone()
    }

    /// 最近一次读取凭据失败的静态原因（读得到时为空）。缺省选择据此不把降级的结论写进记忆（cli `default_model`）。
    pub fn credentials_unreadable(&self) -> Option<&'static str> {
        self.registry.unreadable_reason()
    }

    /// Resolves once a catalog read finds the credentials readable (at once when the latest one did). The
    /// default-model task waits on it to settle the default again (fork spec `fork-rust-credential-cipher.md` F3).
    pub async fn credentials_readable(&self) {
        self.registry.readable().await;
    }

    /// The MCP OAuth state in `credentials.json`, read through the same cipher as the other credentials
    /// (`specs/fork-rust-mcp-oauth.md`).
    pub fn mcp_oauth_store(&self) -> Arc<dyn rust_cli_ext::mcp::oauth::McpOAuthStore> {
        mcp_oauth::CredentialsMcpOAuthStore::new(self.credentials.clone()).into_dyn()
    }

    /// Entropy, clock, egress and loopback for the MCP OAuth flow (`specs/fork-rust-mcp-oauth.md`, PR2).
    pub fn mcp_oauth_runtime(&self) -> Arc<dyn rust_cli_ext::mcp::oauth::McpOAuthRuntime> {
        mcp_oauth::McpOAuthRuntimeImpl::new(self.services.egress.clone()).into_dyn()
    }

    /// 凭据文件 `credentials.json` 的位置。
    pub fn credentials_file(&self) -> &StoragePath {
        self.credentials.file()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// 把当前模型与档位存成新会话的缺省（`/effort`，Node `rememberCurrentModelSelection`，
    /// docs/specs/rust-cli/tui-manage.md §2.2）：写个人配置的 `defaultModelSelection`。返回文件路径。
    pub async fn save_default_model(&self, selection: &ModelSelection) -> Result<String, String> {
        login::save_default_model((&self.personal_config, &self.legacy_config), selection).await
    }

    /// 内置配置的通用规则（显式覆盖的端点按它算能力，model.md §6，修复线 F23）。内置配置读不了时为空规则
    /// （能力是缺省值）。
    pub async fn site_rules(&self) -> SiteRules {
        match self.registry.builtin_config().await {
            Ok(builtin) => SiteRules::new(&builtin),
            Err(_) => SiteRules::default(),
        }
    }

    /// 团队项目不可用的提示（已过期 / 未分配：App 的文案加管理链接，platform.md §9.2）；`-p` 选不出模型时用它代替
    /// 通用的报错。`provider` 是 `--model` 指的 provider（没给时看所有团队 provider）。
    pub async fn team_notice(&self, provider: Option<&str>) -> Option<String> {
        self.registry.team_notice(provider, None).await
    }

    /// 新会话默认使用的模型；没有可用 Provider 时为空。
    pub async fn default_selection(&self) -> Option<ModelSelection> {
        self.registry.current().await.snapshot.default.clone()
    }

    /// 这次请求的凭据与附加的请求头：账号模型有注入的来源时向它要（G8），否则自己算（没有附加的请求头）。
    async fn request_auth(
        &self,
        template: &Template,
        selection: &ModelSelection,
        rejected: Option<&RedactedString>,
        session: Option<&rust_cli_kernel_api::ids::SessionId>,
    ) -> Result<(Option<RedactedString>, Vec<(String, RedactedString)>), ModelError> {
        if let (Access::Account { account_type, mode }, Some(source)) =
            (&template.access, &self.header_source)
        {
            let supplied = source
                .request_auth(HeaderRequest {
                    selection: selection.clone(),
                    access: HeaderAccess::Zhipu {
                        account_type: account_type.clone(),
                        mode: mode.clone(),
                    },
                    session: session.cloned(),
                    rejected_fingerprint: rejected.map(|key| token::fingerprint(key.expose())),
                    expected_account_scope: None,
                })
                .await?;
            return Ok((supplied.api_key, supplied.headers));
        }
        // Fork: ChatGPT Plan (specs/fork-rust-chatgpt-plan.md rule 7). The Host owns the SIWC refresh token and its
        // rotation; a second refresher would revoke the grant (`refresh_token_reused`), so only the Host is asked.
        if template.access == Access::ChatGpt {
            let Some(source) = &self.header_source else {
                return Err(ModelError::Authentication {
                    message: CHATGPT_PLAN_HOST_REQUIRED.to_owned(),
                });
            };
            let supplied = source
                .request_auth(HeaderRequest {
                    selection: selection.clone(),
                    access: HeaderAccess::ChatGptPlan,
                    session: session.cloned(),
                    rejected_fingerprint: rejected.map(|key| token::fingerprint(key.expose())),
                    expected_account_scope: None,
                })
                .await?;
            return Ok((supplied.api_key, supplied.headers));
        }
        Ok((Some(self.credential(template, rejected).await?), Vec::new()))
    }

    /// Fork: Node `refreshOffPeakRequestAuth`. The credentials of a renewed ticket pin the login scope they belong to; the
    /// short-lived Coding Plan token is not part of the pinned snapshot, so each attempt asks the Host for the account's
    /// current one under that scope and swaps it into `X-Coding-Plan-Api-Key`. An answer for another account, or with no
    /// token, fails the attempt. Credentials without a scope are used as they are.
    async fn refresh_ticket_auth(
        &self,
        template: &Template,
        selection: &ModelSelection,
        session: Option<&rust_cli_kernel_api::ids::SessionId>,
        auth: rust_cli_kernel_api::provider::SuppliedAuth,
        rejected_plan: Option<&RedactedString>,
    ) -> Result<(Option<RedactedString>, Vec<(String, RedactedString)>), ModelError> {
        let Some(scope) = auth.account_scope.clone() else {
            return Ok((auth.api_key, auth.headers));
        };
        let owner = match (&template.access, &self.header_source) {
            (Access::Account { account_type, mode }, Some(source)) => {
                Some((account_type, mode, source))
            }
            _ => None,
        };
        let Some((account_type, mode, source)) = owner else {
            return Err(ModelError::Authentication {
                message: "Off-peak request auth owner is unavailable".to_owned(),
            });
        };
        let fresh = source
            .request_auth(HeaderRequest {
                selection: selection.clone(),
                access: HeaderAccess::Zhipu {
                    account_type: account_type.clone(),
                    mode: mode.clone(),
                },
                session: session.cloned(),
                rejected_fingerprint: rejected_plan.map(|key| token::fingerprint(key.expose())),
                expected_account_scope: Some(scope.clone()),
            })
            .await?;
        let token = fresh
            .api_key
            .filter(|key| !key.expose().trim().is_empty())
            .filter(|_| fresh.account_scope.as_deref() == Some(scope.as_str()))
            .ok_or_else(|| ModelError::Authentication {
                message: "project_token_scope_invalidated".to_owned(),
            })?;
        let mut headers = auth.headers;
        headers.retain(|(name, _)| !name.eq_ignore_ascii_case(CODING_PLAN_KEY_HEADER));
        headers.push((CODING_PLAN_KEY_HEADER.to_owned(), token));
        Ok((auth.api_key, headers))
    }

    async fn credential(
        &self,
        template: &Template,
        rejected: Option<&RedactedString>,
    ) -> Result<RedactedString, ModelError> {
        match &template.access {
            Access::ApiKey(key) => Ok(key.clone()),
            Access::Account { account_type, mode } => {
                let team = template
                    .connection
                    .as_ref()
                    .map(|connection| &connection.id);
                self.auth
                    .credential((&template.provider, account_type, mode), team, rejected)
                    .await
            }
            Access::ChatGpt => Err(ModelError::Authentication {
                message: CHATGPT_PLAN_HOST_REQUIRED.to_owned(),
            }),
        }
    }
}

#[async_trait]
impl ModelDirectory for Platform {
    async fn catalog(&self) -> ModelCatalog {
        let current = self.registry.current().await;
        ModelCatalog {
            revision: current.revision,
            models: current.snapshot.catalog(),
            default: current.snapshot.default.clone(),
        }
    }
}

/// 压缩的窗口与输出上限（修复线 F61，platform.md §4）：只读已发布的快照，不重读文件；配置的变化由取目录、取端点时
/// 的重读带进来，最多晚一步。
impl ModelLimits for Platform {
    fn limits(&self, selection: &ModelSelection) -> Option<TokenLimits> {
        self.registry.published().snapshot.limits(selection)
    }
}

#[async_trait]
impl ModelEndpoints for Platform {
    /// 修 bug（工作线 F95，platform.md §3.3、tools-more.md §5 表后）：以前 `maxOutputTokens` 补丁的输入只是配置的上限
    /// （与 `ZCODE_MAX_OUTPUT_TOKENS` 取小），目录模型上 WebSearch 旁路请求自己的 `min(4096, 上限)` 被改写成配置的上限
    /// （GLM-5.3-Flash 发 128000）；Node 的 option map 以请求自己的上限为输入，发 4096。现在请求交来的上限也参与取小。
    ///
    /// 缺口 G8：查询里的会话只给注入的凭据来源用；没有来源时不看它。
    async fn endpoint(&self, query: EndpointQuery<'_>) -> Result<ModelEndpoint, ModelError> {
        let EndpointQuery {
            selection,
            rejected,
            output_limit,
            session,
            ticket,
        } = query;
        let current = self.registry.current().await;
        let Some(template) = current.snapshot.find(selection) else {
            // 凭据读不到时不是“模型不可用”：说明是凭据存储的问题（specs/fork-rust-credential-cipher.md）。
            if let Some(reason) = self.registry.unreadable_reason() {
                return Err(ModelError::Authentication {
                    message: format!(
                        "ZCode credentials could not be read ({reason}); account models are unavailable until they can be read"
                    ),
                });
            }
            // 这个团队项目已过期 / 未分配：照 App 的文案提示（platform.md §9.2）。
            let team = selection.connection.as_deref();
            if let Some(notice) = self
                .registry
                .team_notice(Some(&selection.provider), team)
                .await
            {
                return Err(ModelError::Authentication { message: notice });
            }
            return Err(ModelError::InvalidRequest {
                message: format!(
                    "model {}/{} is not available (check the provider configuration or log in)",
                    selection.provider, selection.model
                ),
            });
        };
        let max_output = [self.max_output_tokens, output_limit]
            .into_iter()
            .flatten()
            .min();
        let mut body_patches = template.patches(selection.reasoning.as_deref(), max_output)?;
        let chatgpt = template.access == Access::ChatGpt;
        if chatgpt {
            let reasoning_written = body_patches
                .iter()
                .any(|patch| patch.get("reasoning").is_some_and(|value| !value.is_null()));
            body_patches.push(chatgpt::request_patch(&template.model, reasoning_written));
        }
        let previous = match rejected.map(|endpoint| &endpoint.credential) {
            Some(Credential::ApiKey(previous)) => Some(previous),
            Some(Credential::None) | None => None,
        };
        // Fork (slice 3 layer B): a ticket of an off-peak run supplies the credentials before the ordinary source (Node
        // `this.requestAuth ?? initial.requestAuthSource`). Without one the path below is the ordinary one.
        let mut scoped = false;
        let (ticket_id, ticket_auth) = match ticket {
            Some(source) => {
                let granted = source.0.acquire().await?;
                (Some(granted.id), granted.auth)
            }
            None => (None, None),
        };
        // Fork: an off-peak request posts to `.../messages` with no `?beta=true`, as Node. The ticket and the provider's
        // mode both name it, so a renewal retry and the compact summary of an off-peak turn (same ticket) agree.
        let off_peak = ticket_id.is_some()
            || matches!(&template.access, Access::Account { mode, .. } if mode == "off-peak");
        let (key, supplied) = match ticket_auth {
            Some(auth) => {
                // A scoped off-peak ticket judges the rejected Coding Plan token, not the ticket's own key (Node
                // `AccountRequestRetry.#token` reads `x-coding-plan-api-key` in off-peak mode).
                let rejected_plan = rejected.and_then(|endpoint| {
                    endpoint
                        .headers
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case(CODING_PLAN_KEY_HEADER))
                        .map(|(_, value)| value)
                });
                scoped = auth.account_scope.is_some();
                self.refresh_ticket_auth(template, selection, session, auth, rejected_plan)
                    .await?
            }
            None => {
                self.request_auth(template, selection, previous, session)
                    .await?
            }
        };
        // 被拒的凭据重新读到的还是同一个（手工 key 不会自己变）：不再重试，直接报鉴权失败。
        if let (Some(previous), Some(key)) = (previous, &key)
            && !scoped
            && previous.expose() == key.expose()
        {
            return Err(ModelError::Authentication {
                message: format!("the credential of {} was rejected", selection.provider),
            });
        }
        let mut headers = template.headers.clone();
        // 账号登录的 provider：配置里静态的鉴权头不发，凭据只来自每请求鉴权（Node `withoutModelAuthHeaders`，工作线
        // F64，model.md §2.4）。以前静态的 `Authorization` 会盖过账号的凭据。
        if matches!(template.access, Access::Account { .. } | Access::ChatGpt) {
            without_auth_headers(&mut headers);
        }
        // Node 的 Provider 适配器对 Anthropic 兼容网关同时发 Bearer；配置里显式给了 Authorization 时以配置为准。
        // 注入的来源给的请求头（G8）：同名时覆盖配置里的。
        for (name, value) in supplied {
            headers.retain(|(known, _)| !known.eq_ignore_ascii_case(&name));
            headers.push((name, value));
        }
        // Fork (slice 3 layer B): the attempt names its ticket; the transport reads it back to renew an expired one.
        if let Some(id) = ticket_id {
            headers.retain(|(known, _)| {
                !known.eq_ignore_ascii_case(rust_cli_kernel_api::off_peak_ticket::TICKET_HEADER)
            });
            headers.push((
                rust_cli_kernel_api::off_peak_ticket::TICKET_HEADER.to_owned(),
                RedactedString::new(id),
            ));
        }
        if let Some(key) = &key
            && template.protocol == WireProtocol::AnthropicMessages
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(header::AUTHORIZATION))
        {
            headers.insert(
                0,
                (
                    header::AUTHORIZATION.to_owned(),
                    header::bearer(key.expose()),
                ),
            );
        }
        Ok(ModelEndpoint {
            protocol: template.protocol,
            base_url: template.base_url.clone(),
            model: template.model.clone(),
            credential: key.map_or(Credential::None, Credential::ApiKey),
            headers,
            body_patches,
            capabilities: template.capabilities,
            renewable: matches!(template.access, Access::Account { .. } | Access::ChatGpt),
            compress_body_over: chatgpt.then_some(chatgpt::COMPRESS_BODY_OVER),
            anthropic_beta_query: !off_peak,
        })
    }

    /// 模板的能力（隐藏的 provider 也能答，与 `endpoint` 相同的查找），不取凭据（修复线 F23）。
    async fn capabilities(&self, selection: &ModelSelection) -> Option<ModelCapabilities> {
        let current = self.registry.current().await;
        current
            .snapshot
            .find(selection)
            .map(|template| template.capabilities)
    }
}

/// The header that carries the account's short-lived Coding Plan token (Node `X-Coding-Plan-Api-Key`).
const CODING_PLAN_KEY_HEADER: &str = "X-Coding-Plan-Api-Key";

/// Fork: standalone `zcode-rs` has no Host to ask for a ChatGPT Plan token (specs/fork-rust-chatgpt-plan.md rule 8).
const CHATGPT_PLAN_HOST_REQUIRED: &str =
    "chatgpt_plan_host_required: ChatGPT Plan models need the ZCode app in Rust mode";

/// 去掉 `authorization` 与 `x-api-key`（名字不分大小写，Node `MODEL_AUTH_HEADER_NAMES`）。
fn without_auth_headers(headers: &mut Vec<(String, RedactedString)>) {
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case(header::AUTHORIZATION)
            && !name.eq_ignore_ascii_case(header::X_API_KEY)
    });
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
