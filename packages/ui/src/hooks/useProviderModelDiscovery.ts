import { useCallback, useEffect, useRef, useState } from "react";
import type { ProviderModelDiscoveryInput, ProviderModelDiscoveryResult } from "@zcode/services";
import { useWorkspaceServices } from "@/hooks/useWorkspaceServices.js";
import { logger } from "@/logger.js";

const AUTO_DISCOVER_DEBOUNCE_MS = 500;

interface ProviderModelDiscoveryState {
  readonly loading: boolean;
  readonly result: ProviderModelDiscoveryResult | null;
}

/**
 * The probe runs on the host that owns the workspace (like useOllamaDetection): a remote workspace
 * reaches a provider on its own loopback or LAN. Provider mutations stay on the local Host.
 */
export function useProviderModelDiscovery(
  workspace: { readonly path: string; readonly identity?: string },
  autoInput?: {
    readonly enabled: boolean;
    readonly apiType: string;
    readonly baseUrl: string;
    readonly apiKey?: string;
  },
): ProviderModelDiscoveryState & {
  discover: (input: ProviderModelDiscoveryInput) => Promise<ProviderModelDiscoveryResult>;
  reset: () => void;
} {
  const { providerSettingsService } = useWorkspaceServices(
    workspace.path,
    null,
    workspace.identity,
  );
  const [state, setState] = useState<ProviderModelDiscoveryState>({ loading: false, result: null });
  const sequenceRef = useRef(0);

  const discover = useCallback(
    async (input: ProviderModelDiscoveryInput): Promise<ProviderModelDiscoveryResult> => {
      const sequence = ++sequenceRef.current;
      setState((current) => ({ ...current, loading: true }));
      let result: ProviderModelDiscoveryResult;
      try {
        result = await providerSettingsService.discoverProviderModels(input);
      } catch (error) {
        logger.warn("[ProviderModelsSection] model discovery failed", error);
        result = {
          ok: false,
          error: error instanceof Error ? error.message : String(error),
        };
      }
      if (sequence === sequenceRef.current) {
        setState({ loading: false, result });
      }
      return result;
    },
    [providerSettingsService],
  );

  const reset = useCallback(() => {
    sequenceRef.current += 1;
    setState({ loading: false, result: null });
  }, []);

  // A new host, address, format or key makes any running or finished result describe another
  // server (loopback on another host is another machine). Not keyed on `enabled`: adding the first
  // model turns auto off while the picker still shows the list.
  useEffect(() => {
    reset();
  }, [
    workspace.path,
    workspace.identity,
    autoInput?.apiType,
    autoInput?.baseUrl,
    autoInput?.apiKey,
    reset,
  ]);

  useEffect(() => {
    if (!autoInput?.enabled) return;
    const timer = setTimeout(() => {
      void discover({
        apiType: autoInput.apiType,
        baseUrl: autoInput.baseUrl,
        ...(autoInput.apiKey !== undefined ? { apiKey: autoInput.apiKey } : {}),
      });
    }, AUTO_DISCOVER_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [autoInput?.enabled, autoInput?.apiType, autoInput?.baseUrl, autoInput?.apiKey, discover]);

  return { ...state, discover, reset };
}
