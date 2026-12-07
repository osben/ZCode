/**
 * Pure helpers for custom provider model discovery (specs/fork-provider-model-discovery.md).
 */
import type { ModelConfigObject } from "@zcode/provider";
import type { DiscoveredProviderModel } from "@zcode/services";

export function shouldAutoDiscover(input: {
  readonly templateId?: string | null;
  readonly baseUrl: string;
  readonly modelCount: number;
  readonly isApiKeyProvider: boolean;
}): boolean {
  if (input.templateId?.trim()) return false;
  if (!input.isApiKeyProvider) return false;
  if (input.modelCount !== 0) return false;
  return input.baseUrl.trim().length > 0;
}

export function countNewDiscoveredModels(
  presentModelIds: readonly string[],
  discovered: readonly DiscoveredProviderModel[],
): number {
  const present = new Set(presentModelIds);
  return discovered.filter((model) => !present.has(model.id)).length;
}

export function planDiscoveredModelAdds(input: {
  readonly presentModelIds: readonly string[];
  readonly discovered: readonly DiscoveredProviderModel[];
  readonly checked: ReadonlySet<string>;
}): readonly { readonly modelId: string; readonly config: ModelConfigObject }[] {
  const present = new Set(input.presentModelIds);
  return input.discovered.flatMap((model) => {
    if (present.has(model.id) || !input.checked.has(model.id)) return [];
    const config: ModelConfigObject =
      model.contextWindow !== undefined
        ? { properties: { contextWindow: model.contextWindow } }
        : {};
    return [{ modelId: model.id, config }];
  });
}
