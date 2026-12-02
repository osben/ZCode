import { z } from "zod";
import {
  parseZCodeBuiltinModelConfigRules,
  parseZCodeBuiltinProviderConfigRules,
  type ModelConfigRules,
  type ProviderConfigMap,
  type ProviderTemplateMap,
} from "@zcode/provider";

export const ZCODE_BUILTIN_RELEASE_SCHEMA_VERSION = 1 as const;
const RETIRED_ZAPI_PROVIDER_ID = "builtin:zapi";

export interface ZCodeBuiltinConfigContent {
  readonly providers: ProviderConfigMap;
  readonly providerTemplates: ProviderTemplateMap;
  readonly modelConfigRules: ModelConfigRules;
}

export interface ZCodeBuiltinRelease {
  readonly schemaVersion: typeof ZCODE_BUILTIN_RELEASE_SCHEMA_VERSION;
  readonly revision: number;
  readonly config: ZCodeBuiltinConfigContent;
}

const releaseSchema = z
  .object({
    schemaVersion: z.literal(ZCODE_BUILTIN_RELEASE_SCHEMA_VERSION),
    revision: z.number().int().nonnegative().max(Number.MAX_SAFE_INTEGER),
    config: z
      .object({
        providerConfigRules: z.unknown(),
        modelConfigRules: z.unknown(),
      })
      .strict(),
  })
  .strict();

export function decodeZCodeBuiltinRelease(input: unknown): ZCodeBuiltinRelease {
  const parsed = releaseSchema.parse(input);
  // Fork: a newer upstream catalog has no ChatGPT plan entries (specs/chatgpt-plan-signin.md "Model catalog").
  const { config } = withForkChatGptPlanEntries(parsed.config);
  const { providers, providerTemplates } = parseZCodeBuiltinProviderConfigRules(
    config.providerConfigRules,
  );
  // ZAPI is no longer a product; an old Remote Release or LKG must not republish it through the target Host Registry
  // after the Renderer static entry has been removed. Reject the entire incompatible Release so Source falls back to a compatible candidate.
  if (providers.has(RETIRED_ZAPI_PROVIDER_ID)) {
    throw new Error(`ZCode Built-in Release 包含已退出的 Provider: ${RETIRED_ZAPI_PROVIDER_ID}`);
  }
  return Object.freeze({
    schemaVersion: ZCODE_BUILTIN_RELEASE_SCHEMA_VERSION,
    revision: parsed.revision,
    config: Object.freeze({
      providers,
      providerTemplates,
      modelConfigRules: parseZCodeBuiltinModelConfigRules(config.modelConfigRules),
    }),
  });
}

export function encodeZCodeBuiltinRelease(release: ZCodeBuiltinRelease): object {
  return {
    schemaVersion: ZCODE_BUILTIN_RELEASE_SCHEMA_VERSION,
    revision: release.revision,
    config: {
      providerConfigRules: {
        templateRules: release.config.providerTemplates.toJSON(),
        providerRules: release.config.providers.toJSON(),
      },
      modelConfigRules: release.config.modelConfigRules.toZCodeBuiltinJSON(),
    },
  };
}

export function serializeZCodeBuiltinRelease(release: ZCodeBuiltinRelease): string {
  return JSON.stringify(encodeZCodeBuiltinRelease(release));
}

/**
 * Fork: ChatGPT plan entries of the builtin catalog (specs/chatgpt-plan-signin.md "Model catalog").
 *
 * The upstream control plane serves a catalog with a higher revision than the fork's bundled one and
 * without these entries. The Host keeps the highest revision, so without this step no ChatGPT plan
 * provider is derived. Every decoded release gets the fork table in place of whatever ChatGPT entries it had.
 * The data mirrors config/provider/zcode-builtin.json (a unit test keeps them equal).
 */

const CHATGPT_PLAN_PROVIDER_ID = "account:chatgpt-plan";

const FORK_CHATGPT_PLAN_MODELS = [
  // [slug, context window, default reasoning level], in the server's order (2026-12-02).
  ["gpt-6.2-sol", 500_000, "low"],
  ["gpt-6.2-astra", 272_000, "low"],
  ["gpt-6.1-terra", 500_000, "low"],
  ["gpt-6.1-sol", 500_000, "low"],
  ["gpt-6-astra", 272_000, "low"],
  ["gpt-6-sol", 272_000, "medium"],
  ["gpt-6-luna", 272_000, "medium"],
  ["gpt-5.6-sol", 272_000, "low"],
  ["gpt-5.6-terra", 272_000, "medium"],
  ["gpt-5.6-luna", 272_000, "medium"],
] as const;

/** Levels every plan model accepts; `max` / `ultra` come only from the live catalog (fork-chatgpt-live-model-catalog.md rule 2). */
export const FORK_CHATGPT_PLAN_REASONING_LEVELS = ["low", "medium", "high", "xhigh"] as const;
export const FORK_CHATGPT_PLAN_REASONING_MAP =
  '{\n  "reasoning": {\n    "effort": reasoningLevel\n  }\n}';

export const FORK_CHATGPT_PLAN_PROVIDER_RULE = {
  providerId: CHATGPT_PLAN_PROVIDER_ID,
  providerName: "ChatGPT Plan",
  config: {
    group: "chatgpt-family",
    builtinModelIds: FORK_CHATGPT_PLAN_MODELS.map(([modelId]) => modelId),
    access: { type: "chatgpt-account" },
    api: { type: "openai-responses", baseUrl: "https://api.openai.com/v1" },
    logo: { type: "builtin", key: "openai" },
  },
} as const;

export const FORK_CHATGPT_PLAN_MODEL_RULES = FORK_CHATGPT_PLAN_MODELS.map(
  ([modelId, contextWindow, defaultLevel]) => ({
    providerId: CHATGPT_PLAN_PROVIDER_ID,
    modelId,
    config: {
      enabled: true,
      properties: { contextWindow },
      optionSpecs: {
        reasoningLevel: {
          values: [...FORK_CHATGPT_PLAN_REASONING_LEVELS],
          default: defaultLevel,
          map: FORK_CHATGPT_PLAN_REASONING_MAP,
        },
      },
    },
  }),
);

export interface RawCatalogConfig {
  readonly providerConfigRules: unknown;
  readonly modelConfigRules: unknown;
}

/**
 * Returns the config with its ChatGPT plan entries replaced by the fork table, and whether that changed
 * anything. The entries are fork-owned: upstream never ships them, and an Active cache written by an older
 * fork build carries a stale list, so they are replaced rather than merged.
 * Shapes it does not recognize are returned unchanged; the release decoder reports them.
 */
export function withForkChatGptPlanEntries<T extends RawCatalogConfig>(
  config: T,
): { config: T; added: boolean } {
  const providerConfigRules = asRecord(config.providerConfigRules);
  const modelConfigRules = asRecord(config.modelConfigRules);
  const providerRules = providerConfigRules?.providerRules;
  if (!providerConfigRules || !modelConfigRules || !Array.isArray(providerRules)) {
    return { config, added: false };
  }
  const modelRules = Array.isArray(modelConfigRules.builtinProviderModelRules)
    ? modelConfigRules.builtinProviderModelRules
    : [];
  const isChatGpt = (rule: unknown) => asRecord(rule)?.providerId === CHATGPT_PLAN_PROVIDER_ID;
  const current = JSON.stringify([providerRules.filter(isChatGpt), modelRules.filter(isChatGpt)]);
  const wanted = JSON.stringify([[FORK_CHATGPT_PLAN_PROVIDER_RULE], FORK_CHATGPT_PLAN_MODEL_RULES]);
  if (current === wanted) return { config, added: false };

  return {
    added: true,
    config: {
      ...config,
      providerConfigRules: {
        ...providerConfigRules,
        providerRules: [
          ...providerRules.filter((rule) => !isChatGpt(rule)),
          structuredClone(FORK_CHATGPT_PLAN_PROVIDER_RULE),
        ],
      },
      modelConfigRules: {
        ...modelConfigRules,
        builtinProviderModelRules: [
          ...modelRules.filter((rule) => !isChatGpt(rule)),
          ...FORK_CHATGPT_PLAN_MODEL_RULES.map((rule) => structuredClone(rule)),
        ],
      },
    } as T,
  };
}

/** True when a raw release file has ChatGPT plan entries that differ from the fork table. */
export function lacksForkChatGptPlanEntries(raw: unknown): boolean {
  const config = asRecord(asRecord(raw)?.config);
  if (!config) return false;
  return withForkChatGptPlanEntries({
    providerConfigRules: config.providerConfigRules,
    modelConfigRules: config.modelConfigRules,
  }).added;
}

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}
