/* eslint-disable max-lines -- The Model Provider settings page coordinates navigation, forms, and OAuth interactions; consolidate it when splitting the page as a whole later. */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useStore } from "zustand";
import { marketingNavigation, finishMarketingNavigation } from "@/lib/marketingNavigation.js";
import {
  getProviderFormApiKey,
  type ProviderSettingsFormProvider,
} from "@/lib/providerSettingsFormTypes.js";
import {
  BIGMODEL_PROVIDER_ID,
  BUILTIN_MODEL_PROVIDER_IDS,
  DesktopCommandIds,
  isStartPlanModelProviderId,
  type BuiltinModelProviderId,
  type ModelConnectivityResult,
  type ProviderFamilyConnectionSelection,
  type ProviderFamilyConnectionSelectionSettings,
  type ProviderFamilyDomain,
  type OAuthProviderId,
  type OAuthAccountAvailability,
  isZaiOAuthProvider,
  resolveModelProviderFamilyIdByProviderId,
  resolveModelProviderFamilySpecByProviderId,
  resolveProviderFamilyDomainFromOAuthProvider,
  resolveStartPlanFamilyFromOAuthProvider,
  toZhOrEnLocale,
  ZAI_PROVIDER_ID,
  toServiceLocale,
} from "@zcode/shared";
import { useZCodeIntl } from "@/i18n/IntlProvider.js";
import { Button } from "@/components/ui/button.js";
import { useConfirmDialog } from "@/hooks/useConfirmDialog.js";
import { useModelProviders } from "@/hooks/useModelProviders.js";
import { useAcpSettingsHost } from "@/hooks/useAcpSettingsHost.js";
import { resolveEntitledAccountProviderAccess } from "@/lib/accountProviderAccess.js";
import { usePlatform } from "@/hooks/usePlatform.js";
import { useServices } from "@/hooks/useServices.js";
import { useZCodeStore } from "@/store/StoreProvider.js";
import { logger } from "@/logger.js";
import {
  PRESET_PROVIDER_SPECS,
  PRESET_SUBSCRIPTION_TIMEOUT_MS,
  BIGMODEL_REGISTRATION_URL,
  type CodingPlanStatus,
  type ModelProviderNavGroup,
} from "./model-provider-section/constants.js";
import { ModelProviderSectionDetail } from "./model-provider-section/Detail.js";
import { ModelProviderSectionLayout } from "./model-provider-section/SectionLayout.js";
import {
  AcpAgentCatalogDetail,
  AcpHostViewPending,
  formatAcpScanError,
  useAcpAgentDetection,
} from "./model-provider-section/AcpAgentsPanel.js";
import { AcpAgentDetail } from "./model-provider-section/AcpAgentCard.js";
import {
  acpProviderId,
  buildAcpAgentSaveInput,
  buildAcpNavigationGroup,
  withoutAcpManagedProviders,
  type AcpAgentFormValues,
  type AcpSavedAccess,
} from "./model-provider-section/acpAgentConfig.js";
import type { AcpAgentSummary } from "@zcode/services";
import { ProviderTemplatePicker } from "./model-provider-section/ProviderTemplatePicker.js";
import { OllamaDetail } from "./model-provider-section/OllamaDetail.js";
import { OLLAMA_PROVIDER_ID } from "./model-provider-section/ollamaSync.js";
import type { CodingPlanLoginOptions } from "./model-provider-section/codingPlanPricingCards.js";
import { useModelProviderNavigation } from "./model-provider-section/useModelProviderNavigation.js";
import { reportPresetSubscriptionSuccess } from "./model-provider-section/oauthActions.js";
import {
  createCodingPlanProviderNodeKey,
  createCustomProviderNodeKey,
  createPresetProviderNodeKey,
} from "./model-provider-section/utils.js";
import {
  confirmAndDeleteModelProvider,
  refreshModelProviderSection,
  refreshProviderPanelAfterAuthChange as refreshModelProviderPanelAfterAuthChange,
} from "./model-provider-section/modelProviderActions.js";
import {
  useCodingPlanAccessRefresh,
  useCodingPlanEntitlements,
} from "./model-provider-section/useCodingPlanEntitlements.js";
import { sortModelProvidersForDisplay } from "@/lib/modelProviderOrdering.js";
import { readCodingPlanPurchaseTokenState } from "@/settings/model-provider-section/codingPlanPurchaseAuth.js";
import { useSettings } from "@/hooks/useSettingService.js";
import { resolveLogoutProviderFamilyDomain } from "@/lib/providerFamilyDomainSettings.js";
import {
  addPendingSettingsSectionListener,
  consumePendingSettingsModelProviderTarget,
  type SettingsModelProviderTarget,
} from "@/lib/settingsNavigation.js";
import { useEnterpriseCodingPlanProducts } from "@/settings/model-provider-section/useEnterpriseCodingPlanProducts.js";

export {
  fuzzyMatch,
  handleEndpointSuggestionPopoverOpenAutoFocus,
  resolveEndpointSuggestionOpenRequest,
} from "./model-provider-section/utils.js";

type CodingPlanConnectionNavItem = Extract<
  ModelProviderNavGroup["items"][number],
  { type: "codingPlan" | "teamPlan" }
>;

export function resolveCodingPlanProviderSyncAttemptKey({
  accountAvailability,
  oauthProviderId,
  providerId,
}: {
  accountAvailability: OAuthAccountAvailability | null;
  oauthProviderId: OAuthProviderId;
  providerId: BuiltinModelProviderId;
}): string | null {
  const family = resolveProviderFamilyDomainFromOAuthProvider(oauthProviderId);
  if (!family || !accountAvailability?.families.includes(family)) return null;
  return `${providerId}:${accountAvailability.userId}:${accountAvailability.sessionRevision}`;
}

export function shouldRetryUnchangedCodingPlanProviderSync({
  attemptKey,
  attemptStatus,
  modeUnchanged,
  selectedKeyUnchanged,
}: {
  attemptKey: string | null;
  attemptStatus: "inFlight" | "succeeded" | "failed" | undefined;
  modeUnchanged: boolean;
  selectedKeyUnchanged: boolean;
}): boolean {
  return modeUnchanged && selectedKeyUnchanged && attemptKey !== null && attemptStatus === "failed";
}

function resolveCodingPlanIntentProviderId(
  target: SettingsModelProviderTarget | undefined,
): BuiltinModelProviderId | null {
  switch (target?.providerId) {
    case BUILTIN_MODEL_PROVIDER_IDS.zaiIndividualCodingPlan:
    case BUILTIN_MODEL_PROVIDER_IDS.zaiTeamCodingPlan:
    case BUILTIN_MODEL_PROVIDER_IDS.zaiStartPlan:
    case BUILTIN_MODEL_PROVIDER_IDS.bigmodelIndividualCodingPlan:
    case BUILTIN_MODEL_PROVIDER_IDS.bigmodelTeamCodingPlan:
    case BUILTIN_MODEL_PROVIDER_IDS.bigmodelStartPlan:
      return target.providerId;
    default:
      return null;
  }
}

function shouldRefreshCodingPlanEntitlementsAfterSave(
  previousProvider: ProviderSettingsFormProvider | undefined,
  nextProvider: ProviderSettingsFormProvider,
): boolean {
  const isCodingPlanProvider =
    nextProvider.providerId === BUILTIN_MODEL_PROVIDER_IDS.zaiIndividualCodingPlan ||
    nextProvider.providerId === BUILTIN_MODEL_PROVIDER_IDS.zaiTeamCodingPlan ||
    nextProvider.providerId === BUILTIN_MODEL_PROVIDER_IDS.zaiStartPlan ||
    nextProvider.providerId === BUILTIN_MODEL_PROVIDER_IDS.bigmodelIndividualCodingPlan ||
    nextProvider.providerId === BUILTIN_MODEL_PROVIDER_IDS.bigmodelTeamCodingPlan ||
    nextProvider.providerId === BUILTIN_MODEL_PROVIDER_IDS.bigmodelStartPlan;
  if (!isCodingPlanProvider) {
    return false;
  }

  // UI settings such as enabled/name/models do not change entitlement lookup credentials.
  // Previously, saving any Coding Plan field refreshed status, briefly loading the sidebar and clearing the selection.
  return (
    (previousProvider ? getProviderFormApiKey(previousProvider).trim() : "") !==
    getProviderFormApiKey(nextProvider).trim()
  );
}

function resolveBuiltinPresetOAuthProvider(
  presetId: BuiltinModelProviderId,
): OAuthProviderId | null {
  if (
    presetId === BUILTIN_MODEL_PROVIDER_IDS.zaiIndividualCodingPlan ||
    presetId === BUILTIN_MODEL_PROVIDER_IDS.zaiTeamCodingPlan ||
    presetId === BUILTIN_MODEL_PROVIDER_IDS.zaiStartPlan
  ) {
    return ZAI_PROVIDER_ID;
  }
  if (
    presetId === BUILTIN_MODEL_PROVIDER_IDS.bigmodelIndividualCodingPlan ||
    presetId === BUILTIN_MODEL_PROVIDER_IDS.bigmodelTeamCodingPlan ||
    presetId === BUILTIN_MODEL_PROVIDER_IDS.bigmodelStartPlan
  ) {
    return BIGMODEL_PROVIDER_ID;
  }
  return null;
}

function shouldShowPresetProviderForActiveOAuth(
  presetId: BuiltinModelProviderId,
  providerFamilyDomain: ProviderFamilyDomain | null | undefined,
  availableFamilies: readonly ProviderFamilyDomain[] = [],
): boolean {
  const presetOAuthProvider = resolveBuiltinPresetOAuthProvider(presetId);
  if (!providerFamilyDomain || !presetOAuthProvider) {
    return true;
  }
  const family = resolveModelProviderFamilyIdByProviderId(presetId);
  return family === providerFamilyDomain || (family !== null && availableFamilies.includes(family));
}

function clearPendingProviderFamilyConnectionSelection(
  selections: ProviderFamilyConnectionSelectionSettings,
  familyId: ProviderFamilyDomain,
  selection: ProviderFamilyConnectionSelection,
): ProviderFamilyConnectionSelectionSettings {
  if (JSON.stringify(selections[familyId]) !== JSON.stringify(selection)) {
    return selections;
  }
  const { [familyId]: _removed, ...rest } = selections;
  return rest;
}

function resolveProviderFamilySideNodeKey(providerId: BuiltinModelProviderId): string | null {
  if (isStartPlanModelProviderId(providerId)) return createCodingPlanProviderNodeKey(providerId);
  const familySpec = resolveModelProviderFamilySpecByProviderId(providerId);
  return familySpec ? createPresetProviderNodeKey(familySpec.startPlanProviderId) : null;
}

function resolveConnectionSelectionForNavItem(
  item: Extract<
    ModelProviderNavGroup["items"][number],
    { type: "preset" | "codingPlan" | "teamPlan" }
  >,
): ProviderFamilyConnectionSelection | null {
  if (item.type === "preset") return null;
  if (item.type === "teamPlan") {
    const productId = item.currentProductId?.trim() ?? "";
    const organizationId = item.organizationId?.trim() ?? "";
    const projectId = item.projectId?.trim() ?? "";
    return productId && organizationId && projectId
      ? { kind: "team-coding-plan", productId, organizationId, projectId }
      : null;
  }
  return isStartPlanModelProviderId(item.presetId) ? null : { kind: "individual-coding-plan" };
}

export function resolveModelProviderSideSelectionKey(
  item: ModelProviderNavGroup["items"][number],
): string {
  if (item.type !== "preset" && item.type !== "codingPlan" && item.type !== "teamPlan") {
    return item.key;
  }
  if (
    item.type === "preset" ||
    (item.type === "codingPlan" && isStartPlanModelProviderId(item.presetId))
  )
    return item.key;
  return resolveProviderFamilySideNodeKey(item.presetId) ?? item.key;
}

/**
 * Model Provider settings receive the Local Host only from SettingsPage; generic provider settings
 * reads and writes never route to a remote workspace's Environment. Two parts follow the host that
 * owns the workspace instead: the Ollama detection probe (specs/ollama-local-provider.md) and the
 * whole ACP agents group (specs/acp-agent-runtime.md "Settings: workspace host"). `workspaceIdentity`
 * exists only to resolve that host, never for generic provider configuration.
 */
export function ModelProviderSection({
  workspacePath = "",
  workspaceIdentity,
  remoteSessionId,
  remoteTarget,
  connectivityWorkspacePath,
  connectivityWorkspaceRequired = false,
  pendingModelProviderTarget,
  onConsumePendingModelProviderTarget,
}: {
  workspacePath?: string;
  /** Only routes the Ollama probe and the ACP group to the workspace's host; see the component comment. */
  workspaceIdentity?: string;
  /** The covered workspace tab's session and target; resolve the ACP group's host like the composer does. */
  remoteSessionId?: string;
  remoteTarget?: unknown;
  connectivityWorkspacePath?: string;
  connectivityWorkspaceRequired?: boolean;
  pendingModelProviderTarget?: SettingsModelProviderTarget;
  onConsumePendingModelProviderTarget?: () => void;
} = {}) {
  const { intl, locale } = useZCodeIntl();
  const confirmDialog = useConfirmDialog();
  const platform = usePlatform();
  const { modelSelectionService, oauthService } = useServices();
  const {
    modelProviders,
    providerTemplates,
    displayOrder,
    loading,
    loadError,
    reload,
    refreshing: modelProvidersRefreshing,
    refresh,
    saveProvider,
    createPersonalProvider,
    addPersonalModel,
    savePersonalModelDraft,
    setPersonalModelEnabled,
    deletePersonalModel,
    deleteProvider,
    reorderProviderModels,
    saveDisplayOrder,
    reorderableProviderIds,
    testModelConnectivity,
    providerSettingsView,
  } = useModelProviders({
    workspacePath,
    connectivityWorkspacePath,
    connectivityWorkspaceRequired,
    connectivityUnavailableMessage: intl.formatMessage({
      id: "settings.modelProvider.testModel.localWorkspaceUnavailable",
    }),
  });
  const entitledAccountProviderIds = useMemo<ReadonlySet<string>>(() => {
    return new Set(
      (providerSettingsView?.providers ?? [])
        .filter(
          (provider) =>
            provider.effectiveConfig.access?.type === "zhipu-account" &&
            provider.effectiveConfig.access.entitled === true,
        )
        .map((provider) => provider.providerId),
    );
  }, [providerSettingsView]);
  const providerConnectionRefreshSignal = providerSettingsView?.revision;
  const [initialModelProviderTarget] = useState(() => consumePendingSettingsModelProviderTarget());
  const [invalidProviderTarget, setInvalidProviderTarget] = useState(() =>
    Boolean(
      initialModelProviderTarget && !resolveCodingPlanIntentProviderId(initialModelProviderTarget),
    ),
  );
  const [selectedNodeKey, setSelectedNodeKey] = useState<string | null>(() => {
    const providerId = resolveCodingPlanIntentProviderId(initialModelProviderTarget);
    return providerId ? resolveProviderFamilySideNodeKey(providerId) : null;
  });
  const [presetSubscriptionProviderId, setPresetSubscriptionProviderId] =
    useState<BuiltinModelProviderId | null>(null);
  const [codingPlanStatusSyncProviderId, setCodingPlanStatusSyncProviderId] =
    useState<BuiltinModelProviderId | null>(null);
  const [codingPlanDisconnectProviderId, setCodingPlanDisconnectProviderId] =
    useState<BuiltinModelProviderId | null>(null);
  // Dead-code cleanup: refreshToken was used only by the retired native purchase panel. Keep the setter for
  // refreshCodingPlanProducts calls after login/unlink so the shared helper signature remains unchanged.
  const [, setCodingPlanProductsRefreshToken] = useState(0);
  const [pendingCreatedProviderId, setPendingCreatedProviderId] = useState<string | null>(null);
  const [templatePickerOpen, setTemplatePickerOpen] = useState(false);
  const [creatingProvider, setCreatingProvider] = useState(false);

  useEffect(() => {
    if (
      !pendingCreatedProviderId ||
      !modelProviders.some((provider) => provider.providerId === pendingCreatedProviderId)
    ) {
      return;
    }
    // saveProvider publishes the shared snapshot before persisting asynchronously. Under load, React may commit
    // selectedNodeKey before the provider list. Navigation correction falls back when a custom key is temporarily
    // missing, and the new provider will not be selected automatically afterward. Select and clear the draft only once the list confirms it.
    setSelectedNodeKey(createCustomProviderNodeKey(pendingCreatedProviderId));
    setPendingCreatedProviderId(null);
  }, [modelProviders, pendingCreatedProviderId]);

  const applyModelProviderTarget = useCallback(
    (target: SettingsModelProviderTarget | undefined) => {
      if (!target) return false;
      const providerId = resolveCodingPlanIntentProviderId(target);
      if (!providerId) {
        // Do not silently ignore an unknown ID: leaving the pending command unconsumed would trap navigation after bad external input.
        // Show an error while preserving the usable page and persistent connection; valid navigation or manual selection can recover.
        logger.warn("[ModelProviderSection] 无法打开目标供应商", { providerId: target.providerId });
        setInvalidProviderTarget(true);
        setTemplatePickerOpen(false);
        return true;
      }

      setInvalidProviderTarget(false);
      setTemplatePickerOpen(false);
      setSelectedNodeKey(resolveProviderFamilySideNodeKey(providerId));
      return true;
    },
    [],
  );

  useEffect(() => {
    if (!pendingModelProviderTarget) {
      return;
    }
    if (applyModelProviderTarget(pendingModelProviderTarget)) {
      onConsumePendingModelProviderTarget?.();
    }
  }, [applyModelProviderTarget, onConsumePendingModelProviderTarget, pendingModelProviderTarget]);

  useEffect(
    () =>
      addPendingSettingsSectionListener((section, detail) => {
        if (section !== "modelProvider") {
          return;
        }
        applyModelProviderTarget(
          detail?.modelProviderId
            ? {
                providerId: detail.modelProviderId,
              }
            : undefined,
        );
      }),
    [applyModelProviderTarget],
  );
  const [accountAvailability, setAccountAvailability] = useState<OAuthAccountAvailability | null>(
    null,
  );
  const activeOAuthProvider = accountAvailability?.loginProvider ?? null;
  const codingPlanPurchaseTokenAuthenticatedByProviderId = useMemo(
    () => readCodingPlanPurchaseTokenState(accountAvailability),
    [accountAvailability],
  );
  const purchaseAuthReadSequence = useRef(0);
  const [pendingConnectionSelections, setPendingConnectionSelections] =
    useState<ProviderFamilyConnectionSelectionSettings>({});
  const presetSubscriptionCompletionProviderIdRef = useRef<BuiltinModelProviderId | null>(null);
  const codingPlanStatusSyncAttemptsRef = useRef(
    new Map<string, "inFlight" | "succeeded" | "failed">(),
  );
  const requestLoginEntry = useZCodeStore((state) => state.requestLoginEntry);
  const setUser = useZCodeStore((state) => state.setUser);
  const oauthError = useZCodeStore((state) => state.oauthError);
  const setOAuthError = useZCodeStore((state) => state.setOAuthError);
  const {
    settings: sharedSettings,
    loading: sharedSettingsLoading,
    error: sharedSettingsError,
    update: updateSharedSettings,
  } = useSettings();
  const authenticatedEnterpriseProducts = useEnterpriseCodingPlanProducts({
    enabled:
      codingPlanPurchaseTokenAuthenticatedByProviderId[
        BUILTIN_MODEL_PROVIDER_IDS.bigmodelTeamCodingPlan
      ] === true,
    authenticated: true,
    family: "bigmodel",
  });
  // Keep Z.ai and BigModel Team Plan handling symmetric. Previously only BigModel used this hook,
  // so Z.ai team subscriptions were never fetched or shown.
  // Z.ai uses its own hook (the zai family uses the zai provider); downstream code merges both families' subscription products.
  const authenticatedZaiEnterpriseProducts = useEnterpriseCodingPlanProducts({
    enabled:
      codingPlanPurchaseTokenAuthenticatedByProviderId[
        BUILTIN_MODEL_PROVIDER_IDS.zaiTeamCodingPlan
      ] === true,
    authenticated: true,
    family: "zai",
  });
  const refreshAuthenticatedEnterpriseProducts = useCallback(async () => {
    await Promise.all([
      authenticatedEnterpriseProducts.refresh(),
      authenticatedZaiEnterpriseProducts.refresh(),
    ]);
  }, [authenticatedEnterpriseProducts, authenticatedZaiEnterpriseProducts]);
  const subscribedTeamProducts = useMemo(
    () => [
      ...(authenticatedEnterpriseProducts.snapshot?.productList.filter(
        (product) => product.subscribed === true,
      ) ?? []),
      ...(authenticatedZaiEnterpriseProducts.snapshot?.productList.filter(
        (product) => product.subscribed === true,
      ) ?? []),
    ],
    [
      authenticatedEnterpriseProducts.snapshot?.productList,
      authenticatedZaiEnterpriseProducts.snapshot?.productList,
    ],
  );
  const connectionSelections = sharedSettings?.providerFamilyConnectionSelections ?? {};
  const familyConnectionSettingsFailed = sharedSettingsError !== null && sharedSettings === null;
  const effectiveConnectionSelections = useMemo(
    () => ({
      ...connectionSelections,
      ...pendingConnectionSelections,
    }),
    [connectionSelections, pendingConnectionSelections],
  );
  // Previously, only a BigModel selectedKey was checked for a team plan, so a Z.ai team key
  // could never trigger the purchased-team fallback. Show it when either family has a persisted team key.
  const showPurchasedTeamPlanFallback = Boolean(
    effectiveConnectionSelections.bigmodel?.kind === "team-coding-plan" ||
    effectiveConnectionSelections.zai?.kind === "team-coding-plan",
  );
  const effectiveProviderFamilyDomain =
    sharedSettings?.providerFamilyDomain ??
    resolveProviderFamilyDomainFromOAuthProvider(activeOAuthProvider);
  // Start 与 Host 共用登录渠道映射：国内登录（zai_cn）未关联时付费家族为空，Start 仍属于 BigModel。
  const startPlanFamilyDomain =
    sharedSettings?.providerFamilyDomain ??
    resolveStartPlanFamilyFromOAuthProvider(activeOAuthProvider);
  const { entitlements: codingPlanEntitlements, refresh: refreshCodingPlanEntitlements } =
    useCodingPlanEntitlements({
      providerSettingsView,
      connectionSelections: effectiveConnectionSelections,
      suppressProviderFingerprintAutoRefresh: codingPlanStatusSyncProviderId !== null,
    });
  useEffect(() => {
    setPendingConnectionSelections((current) => {
      let next = current;
      for (const [familyId, selection] of Object.entries(current) as Array<
        [ProviderFamilyDomain, ProviderFamilyConnectionSelection]
      >) {
        if (JSON.stringify(connectionSelections[familyId]) !== JSON.stringify(selection)) {
          continue;
        }
        // Persisting settings and refreshing hooks after an API Key/Coding Plan tab click are asynchronous.
        // Clear pending only after the persisted snapshot catches up, so the old mode does not briefly restore the previous selection.
        next = clearPendingProviderFamilyConnectionSelection(next, familyId, selection);
      }
      return next;
    });
  }, [connectionSelections]);

  const refreshCodingPlanProducts = useCallback(() => {
    setCodingPlanProductsRefreshToken((current) => current + 1);
  }, []);

  const refreshCodingPlanPurchaseTokenState = useCallback(
    async (
      options: {
        clearUserWhenLoggedOut?: boolean;
        shouldApply?: () => boolean;
      } = {},
    ) => {
      const sequence = ++purchaseAuthReadSequence.current;
      const availability = await oauthService.getAccountAvailability();
      if (
        sequence !== purchaseAuthReadSequence.current ||
        (options.shouldApply && !options.shouldApply())
      )
        return null;
      setAccountAvailability(availability);
      if (!availability.loginProvider && options.clearUserWhenLoggedOut) {
        setUser(null);
        setOAuthError(null);
      }
      return availability.loginProvider;
    },
    [oauthService, setOAuthError, setUser],
  );

  const refreshProviderPanelAfterAuthChange = useCallback(
    async ({
      refreshPlanSnapshots = true,
      refreshReason = "auth",
    }: {
      refreshPlanSnapshots?: boolean;
      refreshReason?: "auth" | "purchase";
    }) => {
      await refreshModelProviderPanelAfterAuthChange({
        refreshModelProviders: refresh,
        refreshCodingPlanEntitlements: () =>
          refreshCodingPlanEntitlements({ force: true, reason: refreshReason }),
        refreshTeamPlanProducts: refreshAuthenticatedEnterpriseProducts,
        refreshCodingPlanProducts,
        refreshPurchaseTokenState: refreshCodingPlanPurchaseTokenState,
        refreshPlanSnapshots,
      });
    },
    [
      refresh,
      refreshAuthenticatedEnterpriseProducts,
      refreshCodingPlanEntitlements,
      refreshCodingPlanProducts,
      refreshCodingPlanPurchaseTokenState,
      refreshModelProviderPanelAfterAuthChange,
    ],
  );

  const syncCodingPlanProviderOnce = useCallback(
    async (
      item: CodingPlanConnectionNavItem,
      options: { userTransition?: boolean; refreshPlanSnapshots?: boolean } = {},
    ) => {
      const attemptKey = resolveCodingPlanProviderSyncAttemptKey({
        accountAvailability,
        oauthProviderId: item.oauthProviderId,
        providerId: item.presetId,
      });
      if (!attemptKey) {
        return;
      }
      if (
        options.userTransition !== true &&
        codingPlanStatusSyncAttemptsRef.current.has(attemptKey)
      ) {
        return;
      }
      codingPlanStatusSyncAttemptsRef.current.set(attemptKey, "inFlight");
      setCodingPlanStatusSyncProviderId(item.presetId);
      try {
        await refreshProviderPanelAfterAuthChange({
          refreshPlanSnapshots: options.refreshPlanSnapshots,
        });
        codingPlanStatusSyncAttemptsRef.current.set(attemptKey, "succeeded");
      } catch (error) {
        // Preserve the failed state explicitly. Automatic hydration does not retry a failed item in a loop,
        // but the user can recover it by selecting the same connection again.
        codingPlanStatusSyncAttemptsRef.current.set(attemptKey, "failed");
        throw error;
      } finally {
        setCodingPlanStatusSyncProviderId((current) =>
          current === item.presetId ? null : current,
        );
      }
    },
    [accountAvailability, refreshProviderPanelAfterAuthChange],
  );

  useEffect(() => {
    let disposed = false;

    void refreshCodingPlanPurchaseTokenState({
      shouldApply: () => !disposed,
    });

    return () => {
      disposed = true;
    };
  }, [providerConnectionRefreshSignal, refreshCodingPlanPurchaseTokenState]);

  const presetProviders = useMemo(
    () =>
      PRESET_PROVIDER_SPECS.filter((preset) =>
        shouldShowPresetProviderForActiveOAuth(
          preset.id,
          effectiveProviderFamilyDomain,
          accountAvailability?.families,
        ),
      ).map((preset) => ({
        ...preset,
        provider: modelProviders.find((provider) => provider.providerId === preset.id) ?? null,
      })),
    [effectiveProviderFamilyDomain, accountAvailability, modelProviders],
  );

  useEffect(() => {
    if (!presetSubscriptionProviderId) {
      return;
    }

    const accountEntitled = Boolean(
      resolveEntitledAccountProviderAccess(providerSettingsView, presetSubscriptionProviderId),
    );
    if (accountEntitled) {
      if (presetSubscriptionCompletionProviderIdRef.current === presetSubscriptionProviderId) {
        return;
      }

      presetSubscriptionCompletionProviderIdRef.current = presetSubscriptionProviderId;
      void (async () => {
        void reportPresetSubscriptionSuccess({
          platform,
          presetId: presetSubscriptionProviderId,
        });
        try {
          // After connect/reauthorization succeeds, the provider apiKey is persisted before the entitlement response.
          // Keep pending until this entitlement refresh finishes, or the Plan Card may briefly show stale plan data or stop loading.
          await refreshProviderPanelAfterAuthChange({});
        } finally {
          presetSubscriptionCompletionProviderIdRef.current = null;
          setCodingPlanStatusSyncProviderId((current) =>
            current === presetSubscriptionProviderId ? null : current,
          );
          setPresetSubscriptionProviderId((current) =>
            current === presetSubscriptionProviderId ? null : current,
          );
        }
      })();
    }
  }, [
    platform,
    presetSubscriptionProviderId,
    providerSettingsView,
    refreshProviderPanelAfterAuthChange,
  ]);

  useEffect(() => {
    if (!presetSubscriptionProviderId) {
      return;
    }

    const timeoutId = setTimeout(() => {
      setCodingPlanStatusSyncProviderId((current) =>
        current === presetSubscriptionProviderId ? null : current,
      );
      setPresetSubscriptionProviderId((current) => {
        if (current !== presetSubscriptionProviderId) {
          return current;
        }
        return null;
      });
    }, PRESET_SUBSCRIPTION_TIMEOUT_MS);

    return () => {
      clearTimeout(timeoutId);
    };
  }, [presetSubscriptionProviderId]);

  // The ACP group configures the workspace's host as one unit (specs/acp-agent-runtime.md "Settings: workspace
  // host"): detection, the ACP providers' saved state and every ACP write use this one resolution.
  const acpHost = useAcpSettingsHost({
    workspacePath,
    workspaceIdentity,
    remoteSessionId,
    remoteTarget,
  });
  const acpView = acpHost.view;
  const acpService = acpHost.providerSettingsService;
  const commitAcpView = acpHost.commitView;
  // Availability comes from the host's detection `supported` (specs/acp-agent-runtime.md "Availability (platform rule)").
  const acpDetection = useAcpAgentDetection(acpService, acpHost.rpcReady);
  const acpScanError = formatAcpScanError(acpDetection, (id) => intl.formatMessage({ id }));
  const acpProviderInfo = useMemo(() => {
    const accessByAgentId = new Map<string, AcpSavedAccess>();
    const conflictAgentIds = new Set<string>();
    const enabledProviderIds = new Set<string>();
    for (const provider of acpView?.providers ?? []) {
      if (!provider.providerId.startsWith("acp:")) continue;
      const agentId = provider.providerId.slice("acp:".length);
      const access = provider.effectiveConfig.access;
      if (access?.type !== "acp-agent") {
        // The stable id is taken by a provider that is not ACP-managed: never
        // edit or delete it from this section.
        conflictAgentIds.add(agentId);
        continue;
      }
      accessByAgentId.set(agentId, {
        command: access.command ?? "",
        args: access.args ?? [],
        env: access.env ?? {},
      });
      if (provider.enabled) enabledProviderIds.add(provider.providerId);
    }
    return { accessByAgentId, conflictAgentIds, enabledProviderIds };
  }, [acpView]);
  const acpEnabledProviderIds = acpProviderInfo.enabledProviderIds;
  const acpManagedAgentIds = useMemo(
    () => new Set(acpProviderInfo.accessByAgentId.keys()),
    [acpProviderInfo.accessByAgentId],
  );
  const acpGroup = useMemo(
    () =>
      buildAcpNavigationGroup({
        title: intl.formatMessage({ id: "settings.modelProvider.acp.title" }),
        detectLabel: intl.formatMessage({ id: "settings.modelProvider.acp.detectEntry" }),
        detectingLabel: intl.formatMessage({ id: "settings.modelProvider.acp.detecting" }),
        detection: acpDetection,
        enabledProviderIds: acpEnabledProviderIds,
        managedAgentIds: acpManagedAgentIds,
        conflictAgentIds: acpProviderInfo.conflictAgentIds,
      }),
    [
      acpDetection,
      acpEnabledProviderIds,
      acpManagedAgentIds,
      acpProviderInfo.conflictAgentIds,
      intl,
    ],
  );

  const { navigationGroups, navigationItems, selectedNavItem, navigationUnavailable } =
    useModelProviderNavigation({
      presetProviders,
      modelProviders,
      entitledAccountProviderIds,
      modelProvidersLoading: loading,
      displayOrder,
      codingPlanEntitlements,
      subscribedTeamProducts,
      providerFamilyDomain: effectiveProviderFamilyDomain,
      startPlanFamilyDomain,
      availableFamilies: accountAvailability?.families,
      connectionSelections: effectiveConnectionSelections,
      pendingConnectionSelections,
      showPurchasedTeamPlanFallback,
      familyConnectionSettingsLoading: sharedSettingsLoading && sharedSettings === null,
      familyConnectionSettingsFailed,
      selectedNodeKey,
      setSelectedNodeKey,
      acpGroup,
      acpDetectionPending: acpDetection.status === "loading",
      intl,
    });
  const selectedPlanAccessKey =
    selectedNavItem?.type === "codingPlan" || selectedNavItem?.type === "teamPlan"
      ? selectedNavItem.key
      : null;
  // Reconcile the plan card on demand whenever the user opens it. The shared freshness window prevents
  // repeated quota requests when switching away and back within a minute. Updating entitlements does not mean the user reopened the plan.
  useCodingPlanAccessRefresh({
    refresh: refreshCodingPlanEntitlements,
    selectedPlanKey: selectedPlanAccessKey,
  });

  useEffect(() => {
    if (selectedNavItem?.type !== "codingPlan" && selectedNavItem?.type !== "teamPlan") {
      return;
    }
    if (
      codingPlanPurchaseTokenAuthenticatedByProviderId[selectedNavItem.presetId] !== true ||
      presetSubscriptionProviderId === selectedNavItem.presetId ||
      codingPlanDisconnectProviderId === selectedNavItem.presetId
    ) {
      return;
    }

    const accountEntitled = selectedNavItem.accountEntitled === true;
    if (accountEntitled) {
      return;
    }

    // This is initial-hydration reconciliation, not a state machine driven by detail status.
    // Run it once per provider/OAuth pair; transitions between checking and the final state must not restart the refresh.
    void syncCodingPlanProviderOnce(selectedNavItem).catch((error) => {
      logger.warn("[ModelProviderSection] 自动同步 Coding Plan provider 失败", {
        providerId: selectedNavItem.presetId,
        error,
      });
    });
  }, [
    codingPlanPurchaseTokenAuthenticatedByProviderId,
    codingPlanDisconnectProviderId,
    presetSubscriptionProviderId,
    selectedNavItem,
    syncCodingPlanProviderOnce,
  ]);

  const handleSave = useCallback(
    async (config: ProviderSettingsFormProvider) => {
      try {
        const previousProvider = modelProviders.find(
          (provider) => provider.providerId === config.providerId,
        );
        // An unusable configuration does not mean the user logged out; saving must not clear the account domain, or the plan cannot become ready after reselection.
        await saveProvider(config);
        if (shouldRefreshCodingPlanEntitlementsAfterSave(previousProvider, config)) {
          refreshCodingPlanEntitlements();
        }
      } catch (error) {
        logger.error("[ModelProviderSection] 保存模型供应商失败", error);
        throw error;
      }
    },
    [modelProviders, refreshCodingPlanEntitlements, saveProvider],
  );

  const handleDelete = useCallback(
    async (provider: ProviderSettingsFormProvider) => {
      await confirmAndDeleteModelProvider({
        provider,
        confirmDialog,
        intl,
        deleteProvider,
      });
    },
    [confirmDialog, deleteProvider, intl],
  );

  const handleOpenApiKeyUrl = useCallback(
    (url: string) => {
      const normalizedUrl = url.trim();
      if (!normalizedUrl) {
        return;
      }
      platform.openExternal(normalizedUrl);
    },
    [platform],
  );

  const handleCodingPlanLogin = useCallback(
    (
      presetId: BuiltinModelProviderId,
      providerId: OAuthProviderId,
      providerName: string,
      status: CodingPlanStatus,
      options?: CodingPlanLoginOptions,
    ) => {
      setPresetSubscriptionProviderId(presetId);
      setCodingPlanStatusSyncProviderId(presetId);
      logger.info("[ModelProviderSection] 请求通过统一登录入口登录并连接 Coding Plan", {
        presetId,
        providerId,
        providerName,
        status,
        forceOAuth: options?.forceOAuth === true,
      });
      void (async () => {
        let availability = accountAvailability;
        const family = resolveProviderFamilyDomainFromOAuthProvider(providerId);
        if (
          options?.forceOAuth !== true &&
          family &&
          !availability?.families.includes(family) &&
          availability?.loginProvider
        ) {
          try {
            availability = await oauthService.refreshAccountProfile();
            setAccountAvailability(availability);
          } catch (error) {
            logger.warn("[ModelProviderSection] 补关联失败，保留当前登录", {
              name: error instanceof Error ? error.name : "unknown",
            });
          }
        }
        if (options?.forceOAuth !== true && family && availability?.families.includes(family)) {
          try {
            await refreshProviderPanelAfterAuthChange({});
          } finally {
            setPresetSubscriptionProviderId((current) => (current === presetId ? null : current));
            setCodingPlanStatusSyncProviderId((current) => (current === presetId ? null : current));
          }
          return;
        }
        const provider = availability?.loginProvider;
        requestLoginEntry(provider && isZaiOAuthProvider(provider) ? provider : undefined);
      })().catch((error) =>
        logger.warn("[ModelProviderSection] 连接套餐失败", {
          name: error instanceof Error ? error.name : "unknown",
        }),
      );
    },
    [accountAvailability, oauthService, refreshProviderPanelAfterAuthChange, requestLoginEntry],
  );

  const handleCodingPlanDisconnect = useCallback(
    async (presetId: BuiltinModelProviderId, providerId: OAuthProviderId, providerName: string) => {
      if (providerId !== BIGMODEL_PROVIDER_ID && providerId !== ZAI_PROVIDER_ID) {
        return;
      }

      setCodingPlanDisconnectProviderId(presetId);
      setCodingPlanStatusSyncProviderId(presetId);
      try {
        logger.info("[ModelProviderSection] 请求解绑 Coding Plan provider", {
          presetId,
          providerId,
          providerName,
        });
        // ZAI/BigModel providers are again mirrors of the App login.
        // Unlink must log out the provider, exit the active provider, and allow the other provider to become available for Connect.
        const nextProviderFamilyDomain = resolveLogoutProviderFamilyDomain({
          currentDomain: sharedSettings?.providerFamilyDomain,
        });
        await oauthService.logout();
        // Coding Plan 官网 webview 使用独立持久 partition，provider Unlink 也属于账号边界。
        if (typeof platform.executeDesktopCommand === "function") {
          await platform.executeDesktopCommand(DesktopCommandIds.ClearCodingPlanWebviewStorage);
        }
        await updateSharedSettings({
          providerFamilyDomain: (nextProviderFamilyDomain ?? "") as never,
          providerFamilyDomainUpdatedAt: Date.now(),
          providerFamilyDomainMigrated: true,
        });
        await refreshCodingPlanPurchaseTokenState({ clearUserWhenLoggedOut: true });
        await refresh();
        // Unlink invalidates batch-preview subscription/authentication state. Refresh the plan card's internal cache,
        // or its buttons will keep using the pre-unlink purchased or authenticated state.
        refreshCodingPlanProducts();
        // The React closure from before unlink may still contain the old Start/Coding provider key.
        // The unlink button waits only for local logout and the provider list refresh; the entitlement hook clears stale state when the new provider snapshot lands.
      } catch (error) {
        logger.error("[ModelProviderSection] 解绑 Coding Plan provider 失败", {
          presetId,
          providerId,
          providerName,
          error,
        });
      } finally {
        setCodingPlanDisconnectProviderId((current) => (current === presetId ? null : current));
        setCodingPlanStatusSyncProviderId((current) => (current === presetId ? null : current));
      }
    },
    [
      oauthService,
      platform,
      updateSharedSettings,
      sharedSettings?.providerFamilyDomain,
      modelSelectionService,
      refresh,
      refreshCodingPlanEntitlements,
      refreshCodingPlanProducts,
      refreshCodingPlanPurchaseTokenState,
    ],
  );

  const persistProviderFamilyModeForNavItem = useCallback(
    async (item: (typeof navigationItems)[number]) => {
      if (item.type !== "preset" && item.type !== "codingPlan" && item.type !== "teamPlan") {
        return;
      }
      const familySpec = resolveModelProviderFamilySpecByProviderId(item.presetId);
      if (!familySpec) {
        return;
      }
      const selection = resolveConnectionSelectionForNavItem(item);
      if (!selection) return;
      const selectionUnchanged =
        JSON.stringify(connectionSelections[familySpec.id]) === JSON.stringify(selection);
      // The same plan may still lack a persisted account domain; reselection must fill it in, without deduplicating against a display-only fallback.
      const modeUnchanged = sharedSettings?.providerFamilyDomain === familySpec.id;
      const selectedKeyUnchanged = selectionUnchanged;
      const planSyncAttemptKey =
        item.type === "codingPlan" || item.type === "teamPlan"
          ? resolveCodingPlanProviderSyncAttemptKey({
              accountAvailability,
              oauthProviderId: item.oauthProviderId,
              providerId: item.presetId,
            })
          : null;
      if (modeUnchanged && selectedKeyUnchanged) {
        const isPlanItem = item.type === "codingPlan" || item.type === "teamPlan";
        const planSyncAttemptStatus = planSyncAttemptKey
          ? codingPlanStatusSyncAttemptsRef.current.get(planSyncAttemptKey)
          : undefined;
        if (
          isPlanItem &&
          shouldRetryUnchangedCodingPlanProviderSync({
            attemptKey: planSyncAttemptKey,
            attemptStatus: planSyncAttemptStatus,
            modeUnchanged,
            selectedKeyUnchanged,
          })
        ) {
          try {
            await syncCodingPlanProviderOnce(item, {
              userTransition: true,
              refreshPlanSnapshots: false,
            });
          } catch (error) {
            logger.warn("[ModelProviderSection] 重试同步 Coding Plan provider 失败", {
              providerId: item.presetId,
              error,
            });
          }
        }
        return;
      }
      setPendingConnectionSelections((current) => ({
        ...current,
        [familySpec.id]: selection,
      }));
      if (planSyncAttemptKey) {
        // Pending state triggers a render first; reserve the slot to prevent the hydration effect from starting a duplicate sync before settings persist.
        codingPlanStatusSyncAttemptsRef.current.set(planSyncAttemptKey, "inFlight");
      }
      try {
        await updateSharedSettings(
          {
            providerFamilyDomain: familySpec.id,
            providerFamilyDomainUpdatedAt: Date.now(),
            providerFamilyDomainMigrated: true,
            providerFamilyConnectionSelections: {
              ...sharedSettings?.providerFamilyConnectionSelections,
              [familySpec.id]: selection,
            },
          },
          {
            // 原因：页面快照可能落后其它窗口；不能把展示/待提交映射当作锁内预期。
            providerFamilyDomain: sharedSettings?.providerFamilyDomain,
            providerFamilyConnectionSelections: sharedSettings?.providerFamilyConnectionSelections,
            providerFamilyDomainUpdatedAt: sharedSettings?.providerFamilyDomainUpdatedAt ?? 0,
          },
        );
        if (item.type === "codingPlan" || item.type === "teamPlan") {
          // The user's action owns the connection-method transition: refresh the target Plan provider once after settings persist.
          await syncCodingPlanProviderOnce(item, {
            userTransition: true,
            refreshPlanSnapshots: false,
          });
        }
      } catch (error) {
        if (planSyncAttemptKey) {
          // Allow the same item to be retried if settings persistence or a later provider sync fails.
          codingPlanStatusSyncAttemptsRef.current.set(planSyncAttemptKey, "failed");
        }
        logger.warn("[ModelProviderSection] 保存模型供应商连接方式失败", {
          familyId: familySpec.id,
          error,
        });
        setPendingConnectionSelections((current) =>
          clearPendingProviderFamilyConnectionSelection(current, familySpec.id, selection),
        );
      }
    },
    [
      accountAvailability,
      connectionSelections,
      sharedSettings,
      syncCodingPlanProviderOnce,
      updateSharedSettings,
    ],
  );

  const handleSelectNavItem = useCallback((item: (typeof navigationItems)[number]) => {
    setInvalidProviderTarget(false);
    setSelectedNodeKey(resolveModelProviderSideSelectionKey(item));
    setTemplatePickerOpen(false);
  }, []);

  const handleSelectConnectionItem = useCallback(
    (item: (typeof navigationItems)[number]) => {
      handleSelectNavItem(item);
      void persistProviderFamilyModeForNavItem(item);
    },
    [handleSelectNavItem, persistProviderFamilyModeForNavItem],
  );

  const handleCreateProvider = useCallback(
    async (input: { templateId?: string; providerName?: string }) => {
      setCreatingProvider(true);
      try {
        const created = await createPersonalProvider({ ...input, locale: toServiceLocale(locale) });
        setPendingCreatedProviderId(created.providerId);
        setSelectedNodeKey(createCustomProviderNodeKey(created.providerId));
        setTemplatePickerOpen(false);
      } catch (error) {
        setPendingCreatedProviderId(null);
        throw error;
      } finally {
        setCreatingProvider(false);
      }
    },
    [createPersonalProvider, locale],
  );

  const marketingRequest = useStore(marketingNavigation, (state) => state.request);
  useEffect(() => {
    if (marketingRequest?.target.page !== "settings" || !marketingRequest.target.provider_id)
      return;
    if (
      loading ||
      modelProvidersRefreshing ||
      sharedSettingsLoading ||
      navigationItems.some((item) => item.type === "codingPlanLoading")
    )
      return;
    const providerId = marketingRequest.target.provider_id;
    const item = navigationItems.find((item) =>
      item.type === "custom"
        ? // The current form contract uses providerId; the legacy id would make every custom provider appear nonexistent.
          item.provider.providerId === providerId
        : "presetId" in item &&
          item.presetId === providerId &&
          (!isStartPlanModelProviderId(providerId) || item.type === "codingPlan"),
    );
    if (!item) {
      finishMarketingNavigation(marketingRequest.id, new Error("marketing_provider_unavailable"));
      return;
    }
    const key = resolveModelProviderSideSelectionKey(item);
    if (selectedNodeKey !== key) {
      // Locate only the sidebar node; do not reuse the mode-aware selection path, which could let promotional navigation change the plan connection.
      setSelectedNodeKey(key);
    } else if (selectedNavItem) {
      finishMarketingNavigation(marketingRequest.id);
    }
  }, [
    marketingRequest,
    loading,
    modelProvidersRefreshing,
    sharedSettingsLoading,
    navigationItems,
    selectedNodeKey,
    selectedNavItem,
  ]);

  const handleReorderProviderIds = useCallback(
    async (orderedGroupProviderIds: string[]) => {
      const groupProviderIdSet = new Set(orderedGroupProviderIds);
      // ACP-managed providers are owned by the ACP section; keep their ids out of the shared display order.
      const currentProviderIds = sortModelProvidersForDisplay(
        withoutAcpManagedProviders(modelProviders),
        displayOrder,
      ).map((provider) => provider.providerId);
      const insertionIndex = currentProviderIds.findIndex((providerId) =>
        groupProviderIdSet.has(providerId),
      );
      if (insertionIndex < 0) {
        return;
      }
      const nextProviderIds = currentProviderIds.filter(
        (providerId) => !groupProviderIdSet.has(providerId),
      );
      nextProviderIds.splice(insertionIndex, 0, ...orderedGroupProviderIds);
      await saveDisplayOrder({
        providerIds: nextProviderIds,
      });
    },
    [displayOrder, modelProviders, saveDisplayOrder],
  );

  const handleTestModel = useCallback(
    async (providerId: string, modelId: string): Promise<ModelConnectivityResult> => {
      return testModelConnectivity(providerId, modelId);
    },
    [testModelConnectivity],
  );

  // ACP agents are stored in the fork-owned sidecar and surface as the derived
  // personal provider `acp:<agentId>`; each action is one atomic sidecar write.
  const findAcpProvider = useCallback(
    (agent: AcpAgentSummary) => {
      const providerId = acpProviderId(agent.agentId);
      const existing = acpView?.providers.find((provider) => provider.providerId === providerId);
      if (existing && existing.effectiveConfig.access?.type !== "acp-agent") {
        throw new Error(
          intl.formatMessage({ id: "settings.modelProvider.acp.conflict" }, { providerId }),
        );
      }
      return existing;
    },
    [acpView, intl],
  );

  const handleAcpEnableAgent = useCallback(
    async (agent: AcpAgentSummary, form: AcpAgentFormValues) => {
      const existing = findAcpProvider(agent);
      commitAcpView(
        await acpService.saveAcpAgent(
          buildAcpAgentSaveInput(agent, form, {
            enabled: true,
            providerName: existing?.providerName,
          }),
        ),
      );
    },
    [acpService, commitAcpView, findAcpProvider],
  );

  const handleAcpUpdateAgent = useCallback(
    async (agent: AcpAgentSummary, form: AcpAgentFormValues) => {
      const existing = findAcpProvider(agent);
      if (!existing) {
        throw new Error(
          intl.formatMessage(
            { id: "settings.modelProvider.acp.conflict" },
            { providerId: acpProviderId(agent.agentId) },
          ),
        );
      }
      commitAcpView(
        await acpService.saveAcpAgent(
          buildAcpAgentSaveInput(agent, form, {
            enabled: existing.enabled,
            providerName: existing.providerName,
          }),
        ),
      );
    },
    [acpService, commitAcpView, findAcpProvider, intl],
  );

  const handleAcpDisableAgent = useCallback(
    async (agent: AcpAgentSummary) => {
      const providerId = acpProviderId(agent.agentId);
      const existing = acpView?.providers.find((provider) => provider.providerId === providerId);
      // Only an ACP-managed provider is switched off; the sidecar keeps its launch config.
      if (existing?.effectiveConfig.access?.type !== "acp-agent") return;
      commitAcpView(
        await acpService.setAcpAgentEnabled({ agentId: agent.agentId, enabled: false }),
      );
    },
    [acpService, acpView, commitAcpView],
  );

  // On a slow first load, returning null left the entire model provider page blank,
  // so the existing sidebar group and refresh button loading states never rendered.
  // Render the layout shell first and show loading per group, so the page does not appear broken.
  const presetLoading = loading || modelProvidersRefreshing;
  const customLoading = loading || modelProvidersRefreshing;

  if (loadError) {
    return (
      <div className="flex min-h-64 flex-col items-center justify-center gap-3 text-ui-base">
        <p className="text-destructive">{loadError.message}</p>
        <Button type="button" variant="outline" onClick={reload}>
          {intl.formatMessage({ id: "common.retry" })}
        </Button>
      </div>
    );
  }

  return (
    <div className="space-y-6">
      <ModelProviderSectionLayout
        description={intl.formatMessage({ id: "settings.modelProviderDescription" })}
        refreshLabel={intl.formatMessage({ id: "settings.modelProvider.refresh" })}
        loadingLabel={intl.formatMessage({ id: "common.loading" })}
        presetLoading={presetLoading}
        customLoading={customLoading}
        onRefresh={() => {
          void (async () => {
            try {
              await oauthService.refreshAccountProfile();
            } catch (error) {
              logger.warn(
                "[ModelProviderSection] Linking the account profile failed; continuing to refresh existing plans",
                {
                  name: error instanceof Error ? error.name : "unknown",
                },
              );
            }
            await refreshCodingPlanPurchaseTokenState();
            // Manually refreshing Settings must also refresh Z.ai and BigModel Team Plan snapshots.
            await refreshModelProviderSection({
              refresh,
              refreshTeamPlanProducts: refreshAuthenticatedEnterpriseProducts,
            });
            await refreshCodingPlanEntitlements();
          })().catch((error) =>
            logger.warn("[ModelProviderSection] Refreshing plans failed", {
              name: error instanceof Error ? error.name : "unknown",
            }),
          );
          // The page refresh also rescans ACP agents, so a newly installed CLI shows up without a reload.
          acpDetection.rescan();
        }}
        addProviderLabel={intl.formatMessage({ id: "settings.modelProvider.addProviderAction" })}
        onAddProvider={() => setTemplatePickerOpen(true)}
        navigationGroups={navigationGroups}
        selectedNodeKey={selectedNodeKey}
        onSelectNavItem={handleSelectNavItem}
        onReorderProviderIds={handleReorderProviderIds}
        reorderableProviderIds={reorderableProviderIds}
      >
        {(invalidProviderTarget || navigationUnavailable) && !templatePickerOpen ? (
          <p role="alert" className="mb-3 text-ui-base text-destructive">
            {intl.formatMessage({
              id: invalidProviderTarget
                ? "settings.modelProvider.navigationUnavailable"
                : "settings.modelProvider.connectionUnavailable",
            })}
          </p>
        ) : null}
        {templatePickerOpen ? (
          <ProviderTemplatePicker
            templates={providerTemplates}
            creating={creatingProvider}
            onBack={() => setTemplatePickerOpen(false)}
            onCreateFromTemplate={(templateId) => {
              return handleCreateProvider({ templateId });
            }}
            onCreateCustom={(label) => {
              return handleCreateProvider({ providerName: label });
            }}
          />
        ) : selectedNavItem?.type === "acpAgent" && acpHost.viewStatus !== "ready" ? (
          <AcpHostViewPending error={acpHost.viewError} onRetry={acpHost.reloadView} />
        ) : selectedNavItem?.type === "acpAgent" ? (
          <AcpAgentDetail
            // The host is part of the key: a launch form seeded from one host's config is never saved to another.
            key={`${acpHost.hostKey}:${selectedNavItem.key}`}
            providerSettingsService={acpService}
            remoteHost={acpHost.isRemote}
            agent={selectedNavItem.agent}
            enabled={selectedNavItem.enabled}
            conflict={selectedNavItem.conflict}
            savedAccess={acpProviderInfo.accessByAgentId.get(selectedNavItem.agentId)}
            scanError={acpScanError}
            rescanning={acpDetection.refreshing}
            onRescan={acpDetection.rescan}
            onEnable={(form) => handleAcpEnableAgent(selectedNavItem.agent, form)}
            onUpdate={(form) => handleAcpUpdateAgent(selectedNavItem.agent, form)}
            onDisable={() => handleAcpDisableAgent(selectedNavItem.agent)}
          />
        ) : selectedNavItem?.type === "ollama" ? (
          <OllamaDetail
            key={selectedNavItem.key}
            workspacePath={workspacePath}
            workspaceIdentity={workspaceIdentity}
            provider={selectedNavItem.provider}
            onCreateProvider={createPersonalProvider}
            onAddModel={addPersonalModel}
            onDeleteModel={deletePersonalModel}
            onOpenProvider={() =>
              setSelectedNodeKey(createCustomProviderNodeKey(OLLAMA_PROVIDER_ID))
            }
          />
        ) : selectedNavItem?.type === "acpDetect" ? (
          <AcpAgentCatalogDetail
            key={`${acpHost.hostKey}:${selectedNavItem.key}`}
            detection={acpDetection}
            remoteHost={acpHost.isRemote}
            status={selectedNavItem.detection}
          />
        ) : (
          <ModelProviderSectionDetail
            workspacePath={workspacePath}
            workspaceIdentity={workspaceIdentity}
            connectionSelections={effectiveConnectionSelections}
            activeProviderFamily={effectiveProviderFamilyDomain}
            providerSettingsView={providerSettingsView}
            selectedNavItem={selectedNavItem}
            navigationItems={navigationItems}
            connectionSettingsFailed={familyConnectionSettingsFailed}
            startPlanSubscriptionCount={(() => {
              const providerId =
                selectedNavItem && "presetId" in selectedNavItem ? selectedNavItem.presetId : null;
              const family = providerId
                ? resolveModelProviderFamilySpecByProviderId(providerId)
                : null;
              const entitlement = family
                ? codingPlanEntitlements[family.startPlanProviderId]
                : null;
              // Show entitlements fetched for the current family; do not use whether Start is selected as a proxy for entitlement count.
              return entitlement?.error
                ? 0
                : (entitlement?.snapshot?.subscription?.details.length ?? 0);
            })()}
            presetLoading={presetLoading}
            codingPlanAuthError={oauthError}
            codingPlanPurchaseTokenAuthenticatedByProviderId={
              codingPlanPurchaseTokenAuthenticatedByProviderId
            }
            presetSubscriptionProviderId={presetSubscriptionProviderId}
            codingPlanStatusSyncProviderId={codingPlanStatusSyncProviderId}
            codingPlanDisconnectProviderId={codingPlanDisconnectProviderId}
            onSave={handleSave}
            onAddPersonalModel={addPersonalModel}
            onSavePersonalModelDraft={savePersonalModelDraft}
            onSetPersonalModelEnabled={setPersonalModelEnabled}
            onDeletePersonalModel={deletePersonalModel}
            onDelete={handleDelete}
            // Provider sidebar reorder permissions were incorrectly reused as a model reorder gate, preventing Effective models from Built-in/Account
            // Providers from being written to Personal modelOrder. Model ordering is independent of the member source.
            onReorderProviderModels={reorderProviderModels}
            onTestModel={handleTestModel}
            onCodingPlanLogin={handleCodingPlanLogin}
            onRetryCodingPlan={() => {
              // Failing to retrieve a key does not mean the login expired; use the Host's manual refresh without clearing OAuth or logging in again.
              logger.info("[ModelProviderSection] 重试获取套餐状态");
              return refresh().then(() =>
                refreshCodingPlanEntitlements({ force: true, reason: "manual" }),
              );
            }}
            onCodingPlanDisconnect={handleCodingPlanDisconnect}
            onOpenApiKeyUrl={handleOpenApiKeyUrl}
            onSelectNavItem={handleSelectConnectionItem}
            onOpenBigModelRegistration={() => {
              // The registration prompt comes from a failed OAuth checking state; restore the normal state after opening registration so the prompt does not get stuck.
              setOAuthError(null);
              setPresetSubscriptionProviderId((current) =>
                current === BUILTIN_MODEL_PROVIDER_IDS.bigmodelIndividualCodingPlan
                  ? null
                  : current,
              );
              platform.openExternal(BIGMODEL_REGISTRATION_URL);
            }}
            onCodingPlanPurchaseComplete={async () => {
              await refreshProviderPanelAfterAuthChange({ refreshReason: "purchase" });
            }}
          />
        )}
      </ModelProviderSectionLayout>
    </div>
  );
}
