import type { ProviderFamilyDomain } from "./model-provider-family.js";

/**
 * OAuth domain type definitions.
 *
 * Sensitive information (such as appSecret) and provider default endpoint configuration
 * belong only in the provider modules under services, never in the shared layer.
 */
import {
  buildChatGptPlanAccountProviderId,
  isChatGptPlanAccountKey,
} from "./model-provider-types.js";

/** Built-in BigModel provider ID. */
export const BIGMODEL_PROVIDER_ID = "bigmodel" as const;

/** Built-in ZAI provider ID. */
export const ZAI_PROVIDER_ID = "zai" as const;
export const ZAI_CN_PROVIDER_ID = "zai_cn" as const;
export const OAUTH_LINKED_BIGMODEL_KEY = "oauth:linked_bigmodel" as const;

export function isZaiOAuthProvider(provider: string | null | undefined): boolean {
  return provider === ZAI_PROVIDER_ID || provider === ZAI_CN_PROVIDER_ID;
}

export function isBuiltinOAuthProvider(provider: string): boolean {
  return isZaiOAuthProvider(provider) || provider === BIGMODEL_PROVIDER_ID;
}

/** 同一 ZCode 主体的关联业务凭据，仅供 Host 内部使用。 */
export interface OAuthLinkedBigModel {
  customerId: string;
  accessToken: string;
}

/** 当前受支持的 Host/CLI 写入方共同维护，用于识别同账号重复登录的不同提交。 */
export const OAUTH_SESSION_REVISION_KEY = "oauth:session_revision" as const;

/** Credential decryption failure error prefix. */
export const CREDENTIAL_DECRYPT_ERROR_PREFIX = "凭据解密失败：" as const;

/** Stable error code for credential decryption failures. */
export const CREDENTIAL_DECRYPT_ERROR_CODE = "ZCODE_CREDENTIAL_DECRYPT_FAILED" as const;

/** Whether the error represents a local credential decryption failure. */
export function isCredentialDecryptError(error: unknown): boolean {
  const code = readCredentialErrorCode(error);
  if (code) {
    return code === CREDENTIAL_DECRYPT_ERROR_CODE;
  }

  // Support legacy errors and old payloads that lost their code across a boundary; new errors should carry the stable code.
  if (readCredentialErrorMessage(error).startsWith(CREDENTIAL_DECRYPT_ERROR_PREFIX)) {
    return true;
  }

  return false;
}

function readCredentialErrorCode(error: unknown): string {
  if (typeof error === "object" && error !== null && "code" in error) {
    return String((error as { code?: unknown }).code ?? "");
  }

  return "";
}

function readCredentialErrorMessage(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }

  if (typeof error === "object" && error !== null && "message" in error) {
    return String((error as { message?: unknown }).message ?? "");
  }

  return "";
}

/** ChatGPT plan (official OpenAI SIWC) OAuth provider ID; an independent identity domain. */
export const CHATGPT_OAUTH_PROVIDER_ID = "chatgpt" as const;

/** OAuth provider identifier. */
export type OAuthProviderId =
  | typeof BIGMODEL_PROVIDER_ID
  | typeof CHATGPT_OAUTH_PROVIDER_ID
  | typeof ZAI_PROVIDER_ID
  | (string & { readonly __oauthProviderBrand?: never });

/** Provider display metadata. */
export interface OAuthProviderMeta {
  id: OAuthProviderId;
  displayName: string;
  enabled: boolean;
  order: number;
}

/** OAuth start request. */
export interface OAuthStartRequest {
  provider: OAuthProviderId;
}

/** OAuth start response. */
export interface OAuthStartResponse {
  provider: OAuthProviderId;
  authorizeUrl: string;
  state: string;
}

/** Application login callback result. */
export interface OAuthSessionCallbackResult {
  kind: "session";
  provider: OAuthProviderId;
  userInfo: {
    id: string;
    username: string;
    displayName: string;
    avatarUrl?: string;
  };
}

/** OAuth deep-link callback result carrying attribution parameters only. */
export interface OAuthAttributionCallbackResult {
  kind: "attribution";
  provider: OAuthProviderId;
  attribution: OAuthLoginAttribution;
}

/** A late deep link after polling completed the same login; callers can ignore it. */
export interface OAuthDuplicateCallbackResult {
  kind: "duplicate";
  provider: OAuthProviderId;
}

/** Normalized OAuth callback result. */
export type OAuthCallbackResult =
  | OAuthSessionCallbackResult
  | OAuthAttributionCallbackResult
  | OAuthDuplicateCallbackResult;

/** State registration used when the Main process routes a deep link. */
export interface OAuthStateRegistration {
  state: string;
  provider?: OAuthProviderId;
}

/** Normalized callback parameters. */
export interface OAuthCallbackParams {
  state: string;
  code: string;
  attribution?: OAuthLoginAttribution;
}

/** OAuth login attribution parameters from the official site redirect page or an ad link. */
export interface OAuthLoginAttribution {
  channel_id?: string;
  utm_source?: string;
  utm_campaign?: string;
}

/** Normalized token structure. */
export interface OAuthTokenSet {
  accessToken: string;
  refreshToken?: string;
  expiresAt?: number;
  zcodeJwtToken?: string;
  linkedBigModel?: OAuthLinkedBigModel;
}

export interface UserInfo {
  id: string;
  username: string;
  displayName: string;
  avatarUrl?: string;
}

export type OAuthCachedSessionRestoreResult =
  | { status: "authenticated"; userInfo: UserInfo }
  | { status: "signed-out" }
  | { status: "reauthentication-required"; reason: "jwt-expired" };

/** 账号能力安全投影；不得在此加入访问 token 或原始后端响应。 */
export interface OAuthAccountAvailability {
  loginProvider: OAuthProviderId | null;
  userId: string | null;
  sessionRevision: string | null;
  families: ProviderFamilyDomain[];
}

/** 受信任嵌入网页的主会话交接。关联业务凭据仍留在 Host，不包含中国区上游 token。 */
export interface OAuthWebsiteSession {
  loginProvider: OAuthProviderId;
  userId: string;
  sessionRevision: string | null;
  zcodeJwtToken: string | null;
  legacyOAuthToken: string | null;
}

/** OAuth owner 已完成会话凭据变更；不携带用户资料或 token。 */
export type OAuthSessionState = "signed-in" | "signed-out";

/** Host 在检测到 ZCode JWT 失效后通知 Renderer 展示确认并重启。 */
export const ZCODE_JWT_INVALID_BROADCAST_CHANNEL = "auth:zcode-jwt-invalid";

export type JwtExpirationResult =
  | { kind: "valid"; expiresAt: number }
  | { kind: "expired"; expiresAt: number }
  | { kind: "unknown" };

/**
 * Parse only the JWT exp claim to determine its local lifetime; this does not verify the signature.
 * Preserve compatibility with legacy or nonstandard tokens whose expiration cannot be confirmed; the server remains the authority on validity.
 */
export function resolveJwtExpiration(
  token: string,
  now = Date.now(),
  clockSkewMs = 30_000,
): JwtExpirationResult {
  try {
    const payloadSegment = token.split(".")[1];
    if (!payloadSegment) {
      return { kind: "unknown" };
    }

    const normalized = payloadSegment.replace(/-/g, "+").replace(/_/g, "/");
    const padded = normalized.padEnd(Math.ceil(normalized.length / 4) * 4, "=");
    const decoded = globalThis.atob(padded);
    const bytes = Uint8Array.from(decoded, (character) => character.charCodeAt(0));
    const payload = JSON.parse(new TextDecoder().decode(bytes)) as { exp?: unknown };
    if (typeof payload.exp !== "number" || !Number.isFinite(payload.exp) || payload.exp <= 0) {
      return { kind: "unknown" };
    }

    const expiresAt = payload.exp * 1_000;
    return now + Math.max(0, clockSkewMs) >= expiresAt
      ? { kind: "expired", expiresAt }
      : { kind: "valid", expiresAt };
  } catch {
    return { kind: "unknown" };
  }
}

/** Normalized user information. */
export interface OAuthUserProfile {
  id: string;
  username: string;
  displayName: string;
  avatarUrl?: string;
  rawProfile?: unknown;
}

/** Logout scope. */
export type OAuthLogoutScope = "active" | "all";

/** ChatGPT plan (SIWC) user summary for UI display. */
export interface SiwcPlanUserSummary {
  displayName: string;
  email: string | null;
  subject: string;
}

/** ChatGPT plan (SIWC) connection status. */
export interface SiwcPlanStatus {
  planUsageEntitled: boolean;
  signedIn: boolean;
  user: SiwcPlanUserSummary | null;
}

/** ChatGPT plan (SIWC) login start result; displayAuthorizeUrl masks id_token_hint/login_hint. */
export interface SiwcLoginStart {
  authorizeUrl: string;
  displayAuthorizeUrl: string;
  state: string;
}

/** ChatGPT plan (SIWC) login poll result; null while the browser has not returned. */
export interface SiwcLoginCompletionResult extends SiwcPlanAccountStatus {
  newUser: boolean;
}

/**
 * Multi-account SIWC credential key names. Pure string builders live here so the
 * Desktop host service and the CLI resolver (deliberately duplicated SIWC stacks)
 * cannot drift; both are pinned by mirrored tests.
 */

/** Credential index of signed-in ChatGPT plan accounts (JSON array, not a secret). */
export const SIWC_ACCOUNT_INDEX_CREDENTIAL_KEY = "oauth:chatgpt:accounts" as const;

/** Per-account SIWC credential keys in the shared credential store. */
export interface SiwcAccountCredentialKeys {
  clientId: string;
  accessToken: string;
  refreshToken: string;
  idToken: string;
  userInfo: string;
  scopes: string;
  accessExpiresAt: string;
  earliestRefreshAt: string;
}

function requireValidSiwcAccountKey(accountKey: string): string {
  const normalized = accountKey.trim();
  if (!isChatGptPlanAccountKey(normalized)) {
    throw new Error(`Invalid ChatGPT plan account key: ${normalized}`);
  }
  return normalized;
}

/** Build the per-account SIWC credential key set (`oauth:chatgpt:<accountKey>:*`). */
export function buildSiwcAccountCredentialKeys(accountKey: string): SiwcAccountCredentialKeys {
  const key = requireValidSiwcAccountKey(accountKey);
  return {
    clientId: `oauth:chatgpt:${key}:client_id`,
    accessToken: `oauth:chatgpt:${key}:access_token`,
    refreshToken: `oauth:chatgpt:${key}:refresh_token`,
    idToken: `oauth:chatgpt:${key}:id_token`,
    userInfo: `oauth:chatgpt:${key}:user_info`,
    scopes: `oauth:chatgpt:${key}:scopes`,
    accessExpiresAt: `oauth:chatgpt:${key}:access_expires_at`,
    earliestRefreshAt: `oauth:chatgpt:${key}:earliest_refresh_at`,
  };
}

/** Account-provider identity key of one ChatGPT plan account slot. */
export function buildSiwcAccountProviderIdentityKey(accountKey: string): string {
  return `account-provider:${buildChatGptPlanAccountProviderId(accountKey)}:identity`;
}

/** Account-provider auth-source key of one ChatGPT plan account slot. */
export function buildSiwcAccountProviderAuthSourceKey(accountKey: string): string {
  return `account-provider:${buildChatGptPlanAccountProviderId(accountKey)}:auth-source`;
}

/**
 * Fork: live ChatGPT plan model catalog (specs/fork-chatgpt-live-model-catalog.md). The Host fetches
 * `GET /v1/models` per account and stores the normalized list under this fork-owned credential key; the Node
 * derivation and zcode-rs read the same record.
 */
export function buildChatGptPlanModelCatalogCredentialKey(accountKey: string): string {
  return `fork_chatgpt-plan:${requireValidSiwcAccountKey(accountKey)}:models`;
}

/** One model of the live catalog, normalized. Optional fields are present only when the server sent them. */
export interface ChatGptPlanCatalogModel {
  readonly slug: string;
  readonly displayName?: string;
  readonly contextWindow?: number;
  readonly reasoningLevels?: readonly string[];
  readonly defaultReasoningLevel?: string;
}

const CHATGPT_PLAN_MODEL_CATALOG_VERSION = 1;

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function normalizeCatalogModel(input: {
  slug: unknown;
  displayName: unknown;
  contextWindow: unknown;
  reasoningLevels: readonly unknown[] | undefined;
  defaultReasoningLevel: unknown;
}): ChatGptPlanCatalogModel | undefined {
  const slug = nonEmptyString(input.slug);
  if (!slug) return undefined;
  const displayName = nonEmptyString(input.displayName);
  const contextWindow =
    typeof input.contextWindow === "number" &&
    Number.isInteger(input.contextWindow) &&
    input.contextWindow > 0
      ? input.contextWindow
      : undefined;
  const levels: string[] = [];
  for (const level of input.reasoningLevels ?? []) {
    const value = nonEmptyString(level);
    if (value && !levels.includes(value)) levels.push(value);
  }
  const defaultLevel = nonEmptyString(input.defaultReasoningLevel);
  return {
    slug,
    ...(displayName ? { displayName } : {}),
    ...(contextWindow ? { contextWindow } : {}),
    ...(levels.length > 0 ? { reasoningLevels: levels } : {}),
    ...(defaultLevel && levels.includes(defaultLevel)
      ? { defaultReasoningLevel: defaultLevel }
      : {}),
  };
}

function asObject(value: unknown): Record<string, unknown> | undefined {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function uniqueBySlug(models: readonly (ChatGptPlanCatalogModel | undefined)[]) {
  const result: ChatGptPlanCatalogModel[] = [];
  for (const model of models) {
    if (model && !result.some((existing) => existing.slug === model.slug)) result.push(model);
  }
  return result;
}

/**
 * Parse a `GET /v1/models` body: entries with `visibility == "list"`, in server order, first slug wins.
 * Returns undefined when the body has no `models` array or no listed model.
 */
export function parseChatGptPlanModelsResponse(
  body: unknown,
): readonly ChatGptPlanCatalogModel[] | undefined {
  const entries = asObject(body)?.models;
  if (!Array.isArray(entries)) return undefined;
  const models = uniqueBySlug(
    entries.map((entry) => {
      const model = asObject(entry);
      if (!model || model.visibility !== "list") return undefined;
      const levels = Array.isArray(model.supported_reasoning_levels)
        ? model.supported_reasoning_levels.map((level) => asObject(level)?.effort)
        : undefined;
      return normalizeCatalogModel({
        slug: model.slug,
        displayName: model.display_name,
        contextWindow: model.context_window,
        reasoningLevels: levels,
        defaultReasoningLevel: model.default_reasoning_level,
      });
    }),
  );
  return models.length > 0 ? models : undefined;
}

/** The stored record; no timestamps, so an unchanged catalog serializes to the same string. */
export function serializeChatGptPlanModelCatalog(
  models: readonly ChatGptPlanCatalogModel[],
): string {
  return JSON.stringify({ version: CHATGPT_PLAN_MODEL_CATALOG_VERSION, models });
}

/** Parse a stored record; an unreadable, other-version or empty record counts as absent. */
export function parseChatGptPlanModelCatalogRecord(
  raw: string | null | undefined,
): readonly ChatGptPlanCatalogModel[] | undefined {
  if (!raw?.trim()) return undefined;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return undefined;
  }
  const record = asObject(parsed);
  if (record?.version !== CHATGPT_PLAN_MODEL_CATALOG_VERSION || !Array.isArray(record.models)) {
    return undefined;
  }
  const models = uniqueBySlug(
    record.models.map((entry) => {
      const model = asObject(entry);
      if (!model) return undefined;
      return normalizeCatalogModel({
        slug: model.slug,
        displayName: model.displayName,
        contextWindow: model.contextWindow,
        reasoningLevels: Array.isArray(model.reasoningLevels) ? model.reasoningLevels : undefined,
        defaultReasoningLevel: model.defaultReasoningLevel,
      });
    }),
  );
  return models.length > 0 ? models : undefined;
}

/** Cross-process refresh lock file name of one ChatGPT plan account (host and CLI must match). */
export function buildSiwcAccountRefreshLockFileName(accountKey: string): string {
  return `siwc-chatgpt.${requireValidSiwcAccountKey(accountKey)}.refresh`;
}

/**
 * Cross-process lock guarding shared SIWC account-file mutations (legacy migration and the
 * account-index read-merge-write). Host and CLI must use the same name; the lock file lives
 * next to the shared credentials file in both processes.
 */
export const SIWC_ACCOUNTS_LOCK_FILE_NAME = "siwc-chatgpt.accounts" as const;

/** Pre-multi-account flat credential keys; read-only input for the one-time migration. */
export const SIWC_LEGACY_CREDENTIAL_KEYS = {
  clientId: "oauth:chatgpt:client_id",
  accessToken: "oauth:chatgpt:access_token",
  refreshToken: "oauth:chatgpt:refresh_token",
  idToken: "oauth:chatgpt:id_token",
  userInfo: "oauth:chatgpt:user_info",
  scopes: "oauth:chatgpt:scopes",
  accessExpiresAt: "oauth:chatgpt:access_expires_at",
  earliestRefreshAt: "oauth:chatgpt:earliest_refresh_at",
  providerIdentity: "account-provider:account:chatgpt-plan:identity",
  providerAuthSource: "account-provider:account:chatgpt-plan:auth-source",
} as const;

/** Signed-in account descriptor persisted in the account index (no secrets). */
export interface SiwcStoredAccountRecord {
  accountKey: string;
  sub: string;
  email: string | null;
  name: string | null;
  addedAt: string;
}

/**
 * One ChatGPT plan usage window (5-hour primary or weekly secondary) captured
 * passively from model response headers. `resetsAt` is the RFC3339 string kept
 * verbatim from the `x-codex-*-reset-at` header.
 */
export interface SiwcPlanUsageWindow {
  usedPercent: number;
  windowMinutes?: number;
  resetsAt?: string;
}

/** Latest ChatGPT plan usage snapshot of one account (primary 5h window; weekly secondary when reported). */
export interface SiwcPlanUsageSnapshot {
  primary: SiwcPlanUsageWindow;
  secondary?: SiwcPlanUsageWindow;
}

/** Connection status of one signed-in ChatGPT plan account (user is always present). */
export interface SiwcPlanAccountStatus extends Omit<SiwcPlanStatus, "user"> {
  accountKey: string;
  user: SiwcPlanUserSummary;
}

/** An indexed ChatGPT plan account whose tokens were revoked or expired; it needs a fresh sign-in. */
export interface SiwcPlanReconnectAccount {
  accountKey: string;
  user: SiwcPlanUserSummary;
}

/** Aggregate status across all signed-in ChatGPT plan accounts. */
export interface SiwcPlanAccountsStatus {
  accounts: readonly SiwcPlanAccountStatus[];
  /**
   * Accounts still in the index without tokens (terminal refresh failure). Kept apart from
   * `accounts`, which feeds the provider registry and entitlement, so they never become
   * selectable models (specs/chatgpt-plan-signin.md "Reconnect required").
   */
  reconnectRequired?: readonly SiwcPlanReconnectAccount[];
}
