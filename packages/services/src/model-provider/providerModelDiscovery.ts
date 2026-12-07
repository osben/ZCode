/**
 * Read-only fetch of `<baseUrl>/models` for custom providers in Model Settings
 * (specs/fork-provider-model-discovery.md). Runs on the workspace host like detectOllama; never writes settings.
 */
import { createServiceLogger } from "../logger/serviceLogger.js";

export interface ProviderModelDiscoveryInput {
  readonly apiType: string;
  readonly baseUrl: string;
  readonly apiKey?: string;
}

export interface DiscoveredProviderModel {
  readonly id: string;
  readonly name?: string;
  readonly contextWindow?: number;
}

export type ProviderModelDiscoveryResult =
  | { readonly ok: true; readonly models: readonly DiscoveredProviderModel[] }
  | { readonly ok: false; readonly error: string };

export interface ProviderModelDiscoveryDependencies {
  readonly fetch?: typeof globalThis.fetch;
}

const REQUEST_TIMEOUT_MS = 5_000;
const MAX_PAGES = 10;
const PAGE_LIMIT = 1000;
const LOOPBACK_HOSTS = new Set(["localhost", "[::1]"]);

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function positiveInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isInteger(value) && value > 0 ? value : undefined;
}

function isLoopbackHost(hostname: string): boolean {
  return LOOPBACK_HOSTS.has(hostname) || /^127(?:\.\d{1,3}){3}$/.test(hostname);
}

/**
 * Builds `GET` URL; null when the address is not http(s). A scheme-less address is read as http
 * only for a loopback host, so a key is never sent in plain text to a remote host by guesswork.
 */
export function joinProviderModelsUrl(baseUrl: string): string | null {
  const trimmed = baseUrl.trim();
  if (!trimmed) return null;
  const hasScheme = /^[a-z][a-z0-9+.-]*:\/\//i.test(trimmed);
  let url: URL;
  try {
    url = new URL(hasScheme ? trimmed : `http://${trimmed}`);
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  if (!hasScheme && !isLoopbackHost(url.hostname)) return null;
  const path = url.pathname.replace(/\/+$/, "");
  return `${url.protocol}//${url.host}${path}/models`;
}

export function buildProviderModelsRequestHeaders(
  apiType: string,
  apiKey?: string,
): Record<string, string> {
  const headers: Record<string, string> = { accept: "application/json" };
  const key = apiKey?.trim();
  if (!key) return headers;
  if (apiType === "anthropic-messages") {
    headers["x-api-key"] = key;
    headers.authorization = `Bearer ${key}`;
    headers["anthropic-version"] = "2023-06-01";
    return headers;
  }
  if (apiType === "openai-chat-completions" || apiType === "openai-responses") {
    headers.authorization = `Bearer ${key}`;
  }
  return headers;
}

/**
 * Maps a fetch failure to a fixed category. Raw messages are never returned: fetch puts header values
 * (the api key included) into some of them, for example an invalid header value with a newline.
 */
function describeError(error: unknown): string {
  if (error instanceof Error) {
    if (error.name === "TimeoutError" || error.name === "AbortError") return "timed out";
    const cause = asRecord((error as { cause?: unknown }).cause);
    if (typeof cause?.code === "string" && /^[A-Z][A-Z0-9_]*$/.test(cause.code)) return cause.code;
  }
  return "request failed";
}

function resolveModelId(entry: Record<string, unknown>): string | null {
  if (typeof entry.id === "string" && entry.id.trim()) return entry.id.trim();
  if (typeof entry.name === "string" && entry.name.trim()) return entry.name.trim();
  if (typeof entry.model === "string" && entry.model.trim()) return entry.model.trim();
  return null;
}

function resolveDisplayName(entry: Record<string, unknown>, id: string): string | undefined {
  const rawName = typeof entry.name === "string" ? entry.name.trim() : "";
  const rawDisplay = typeof entry.display_name === "string" ? entry.display_name.trim() : "";
  const candidate = rawName || rawDisplay;
  if (candidate && candidate !== id) return candidate;
  return undefined;
}

function resolveContextWindow(entry: Record<string, unknown>): number | undefined {
  for (const field of [
    entry.context_length,
    entry.context_window,
    entry.max_model_len,
    entry.max_context_length,
  ]) {
    const value = positiveInt(field);
    if (value !== undefined) return value;
  }
  const meta = asRecord(entry.meta);
  const fromMeta = positiveInt(meta?.n_ctx);
  if (fromMeta !== undefined) return fromMeta;
  const topProvider = asRecord(entry.top_provider);
  return positiveInt(topProvider?.context_length);
}

export function parseProviderModelsPayload(
  body: unknown,
): readonly DiscoveredProviderModel[] | null {
  const record = asRecord(body);
  const listed = Array.isArray(record?.data)
    ? record.data
    : Array.isArray(record?.models)
      ? record.models
      : null;
  if (!listed) return null;
  const seen = new Set<string>();
  const models: DiscoveredProviderModel[] = [];
  for (const raw of listed) {
    const entry = asRecord(raw);
    if (!entry) continue;
    const id = resolveModelId(entry);
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const name = resolveDisplayName(entry, id);
    const contextWindow = resolveContextWindow(entry);
    models.push({
      id,
      ...(name ? { name } : {}),
      ...(contextWindow !== undefined ? { contextWindow } : {}),
    });
  }
  return models;
}

export async function discoverProviderModels(
  input: ProviderModelDiscoveryInput,
  dependencies: ProviderModelDiscoveryDependencies = {},
): Promise<ProviderModelDiscoveryResult> {
  const fetchImpl = dependencies.fetch ?? globalThis.fetch;
  const log = createServiceLogger("provider-model-discovery");
  const modelsUrl = joinProviderModelsUrl(input.baseUrl);
  if (modelsUrl === null) {
    log.info(undefined, "Provider model discovery finished", {
      ok: false,
      error: "invalid address",
    });
    return { ok: false, error: "invalid address" };
  }
  const fail = (error: string): ProviderModelDiscoveryResult => {
    log.info(undefined, "Provider model discovery finished", { ok: false, error });
    return { ok: false, error };
  };
  const headers = buildProviderModelsRequestHeaders(input.apiType, input.apiKey);
  try {
    const listed: DiscoveredProviderModel[] = [];
    let pageUrl: string | null = modelsUrl;
    for (let page = 0; pageUrl !== null && page < MAX_PAGES; page += 1) {
      const response = await fetchImpl(pageUrl, {
        method: "GET",
        headers,
        // A cross-origin redirect keeps custom headers such as x-api-key; never follow one with credentials.
        redirect: "error",
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
      if (!response.ok) return fail(`HTTP ${response.status}`);
      let body: unknown;
      try {
        body = await response.json();
      } catch {
        return fail("invalid response");
      }
      const models = parseProviderModelsPayload(body);
      if (models === null) return fail("invalid response");
      listed.push(...models);
      // Anthropic's /v1/models pages its list (20 per page by default, up to 1000 with `limit`).
      const record = asRecord(body);
      pageUrl =
        record?.has_more === true && typeof record.last_id === "string" && record.last_id
          ? `${modelsUrl}?after_id=${encodeURIComponent(record.last_id)}&limit=${PAGE_LIMIT}`
          : null;
    }
    // A partial list would look complete in the picker.
    if (pageUrl !== null) return fail("too many models");
    const seen = new Set<string>();
    const models = listed.filter((model) => !seen.has(model.id) && seen.add(model.id));
    log.info(undefined, "Provider model discovery finished", {
      ok: true,
      modelCount: models.length,
    });
    return { ok: true, models };
  } catch (error) {
    return fail(describeError(error));
  }
}
