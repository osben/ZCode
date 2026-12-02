import {
  BUILTIN_MODEL_PROVIDER_IDS,
  type ChatGptPlanCatalogModel,
  buildChatGptPlanAccountProviderId,
  isChatGptPlanAccountKey,
} from "@zcode/shared/model-provider-types";
import {
  ModelConfig,
  ModelConfigRules,
  ProviderConfigMap,
  type ModelConfigRule,
} from "./config/index.js";
import type { ProviderConfigSnapshot, ProviderSource } from "./sources.js";

/** One signed-in ChatGPT plan account to expose as a derived provider entry. */
export interface DerivedChatGptPlanAccount {
  /** Slot key (sha256(sub) prefix); also the provider id suffix. */
  readonly accountKey: string;
  /** Picker group label (the account's email or name fallback). */
  readonly providerName: string;
  /**
   * Process-keyed fingerprint of the account key and display label, supplied by node-side
   * callers. It is included in the revision so account-set and label changes republish the
   * derived snapshot without exposing identifiers or display names.
   */
  readonly revisionKey: string;
  /**
   * The account's live model catalog (specs/fork-chatgpt-live-model-catalog.md rule 16); absent means the
   * template's list. Callers fold it into `revisionKey` so a changed catalog republishes.
   */
  readonly models?: readonly ChatGptPlanCatalogModel[];
}

/** Context window of a live model the template does not know (the plan's common window). */
const FALLBACK_CONTEXT_WINDOW = 272_000;
const FALLBACK_REASONING_MAP = '{\n  "reasoning": {\n    "effort": reasoningLevel\n  }\n}';

/**
 * Derive per-account ChatGPT plan provider entries from the builtin catalog template rule.
 *
 * The base builtin entry (`account:chatgpt-plan`) is dropped and replaced by one entry per
 * signed-in account (`account:chatgpt-plan:<accountKey>`), cloning the template's api config,
 * model list, and exact provider-model rules (rules match by exact provider id, so the clones
 * must exist or the derived models lose `enabled` / `contextWindow`). The snapshot revisions
 * gain an account-set suffix: the registry deduplicates by revision, so a changed account set
 * must produce a different revision or derived entries would never republish.
 */
export function deriveChatGptPlanAccountConfigSnapshot(
  snapshot: ProviderConfigSnapshot,
  accounts: readonly DerivedChatGptPlanAccount[],
): ProviderConfigSnapshot {
  const baseId = BUILTIN_MODEL_PROVIDER_IDS.chatgptPlan;
  const validAccounts = dedupeByAccountKey(
    accounts.filter((account) => isChatGptPlanAccountKey(account.accountKey)),
  );

  // The account-set suffix goes ONLY on the top-level revision (registry deduplication is
  // revision-based, so a changed account set must produce a different revision or derived
  // entries would never republish). zcodeBuiltinRevision stays raw: account snapshots carry
  // it as basedOnZCodeBuiltinRevision and workers compare it against their own config, so it
  // must remain the plain builtin revision on every side.
  const accountSuffix = validAccounts.length
    ? `#chatgpt:${validAccounts
        .map((account) => account.revisionKey)
        .sort()
        .join(",")}`
    : "";

  const providers = new ProviderConfigMap(
    snapshot.zcodeBuiltinProviders.rules().flatMap((rule) => {
      if (rule.providerId !== baseId) return [rule];
      return validAccounts.flatMap((account) => [
        {
          providerId: buildChatGptPlanAccountProviderId(account.accountKey),
          providerName: account.providerName,
          ...(rule.templateId !== undefined ? { templateId: rule.templateId } : {}),
          ...(rule.enabled !== undefined ? { enabled: rule.enabled } : {}),
          config: account.models?.length
            ? rule.config.withBuiltinModelIds(account.models.map((model) => model.slug))
            : rule.config,
        },
      ]);
    }),
  );

  const builtinRules = snapshot.zcodeBuiltinModelRules.rules();
  const isTemplateModelRule = (
    rule: ModelConfigRule,
  ): rule is Extract<ModelConfigRule, { type: "provider-model" }> =>
    rule.type === "provider-model" && rule.providerId === baseId;
  const templateModelRules = builtinRules.filter(isTemplateModelRule);
  const modelRules = new ModelConfigRules([
    // Only exact provider-model rules carry a providerId; template/match rules keep as-is.
    ...builtinRules.filter((rule) => !isTemplateModelRule(rule)),
    ...validAccounts.flatMap((account) => {
      const providerId = buildChatGptPlanAccountProviderId(account.accountKey);
      if (!account.models?.length) {
        return templateModelRules.map((rule) => ({ ...rule, providerId }));
      }
      return account.models.map((model) =>
        liveModelRule(
          providerId,
          model,
          templateModelRules.find((rule) => rule.modelId === model.slug),
        ),
      );
    }),
  ]);

  return Object.freeze({
    ...snapshot,
    revision: `${snapshot.revision}${accountSuffix}`,
    zcodeBuiltinProviders: providers,
    zcodeBuiltinModelRules: modelRules,
  });
}

/** One model rule of an account with a live catalog: the template rule for the slug, overlaid with the catalog. */
function liveModelRule(
  providerId: string,
  model: ChatGptPlanCatalogModel,
  template: ModelConfigRule | undefined,
): ModelConfigRule {
  const base =
    template?.config ??
    ModelConfig.fromData({ enabled: true, properties: { contextWindow: FALLBACK_CONTEXT_WINDOW } });
  const levels = model.reasoningLevels;
  const templateSpec = base.optionSpecs?.reasoningLevel?.toJSON();
  const templateDefault =
    typeof templateSpec?.default === "string" && levels?.includes(templateSpec.default)
      ? templateSpec.default
      : null;
  const live = ModelConfig.fromData({
    ...(model.contextWindow ? { properties: { contextWindow: model.contextWindow } } : {}),
    ...(levels?.length
      ? {
          optionSpecs: {
            reasoningLevel: {
              values: [...levels],
              // null clears a template default the live levels do not offer.
              default: model.defaultReasoningLevel ?? templateDefault,
              map: templateSpec?.map ?? FALLBACK_REASONING_MAP,
            },
          },
        }
      : {}),
  });
  return {
    type: "provider-model",
    providerId,
    modelId: model.slug,
    config: base.overlay(live),
  };
}

function dedupeByAccountKey(
  accounts: readonly DerivedChatGptPlanAccount[],
): readonly DerivedChatGptPlanAccount[] {
  const seen = new Set<string>();
  const result: DerivedChatGptPlanAccount[] = [];
  for (const account of accounts) {
    const key = account.accountKey.trim();
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(key === account.accountKey ? account : { ...account, accountKey: key });
  }
  return result;
}

/**
 * Wrap a provider config source so every read derives per-account ChatGPT plan entries.
 * Change events of the wrapped source are forwarded as-is; account-set changes republish
 * through the reader's own refresh cycle (the account layer re-reads on credential changes).
 * Account enumeration failures degrade to "no chatgpt entries" — an unreadable credential
 * store must not take down the whole provider registry (the account layer surfaces the
 * auth problem through its own refresh).
 */
export function createDerivedChatGptPlanConfigSource(
  source: ProviderSource<ProviderConfigSnapshot>,
  listAccounts: () => Promise<readonly DerivedChatGptPlanAccount[]>,
): ProviderSource<ProviderConfigSnapshot> {
  return {
    async read() {
      const [snapshot, accounts] = await Promise.all([
        source.read(),
        listAccounts().catch(() => [] as const),
      ]);
      return deriveChatGptPlanAccountConfigSnapshot(snapshot, accounts);
    },
    onDidChange(listener) {
      return source.onDidChange(listener);
    },
  };
}
