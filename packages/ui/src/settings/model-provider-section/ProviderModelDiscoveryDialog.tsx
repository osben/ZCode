import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ModelConfigObject } from "@zcode/provider";
import type { DiscoveredProviderModel, ProviderModelDiscoveryResult } from "@zcode/services";
import {
  TID_MODEL_PROVIDER_DISCOVERY_ADD_BUTTON,
  TID_MODEL_PROVIDER_DISCOVERY_DIALOG,
  TID_MODEL_PROVIDER_DISCOVERY_ROW,
  testId,
} from "@zcode/shared/test-ids";
import { Button } from "@/components/ui/button.js";
import { Checkbox } from "@/components/ui/checkbox.js";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog.js";
import { Spinner } from "@/components/ui/spinner.js";
import { useZCodeIntl } from "@/i18n/IntlProvider.js";
import { formatModelContextWindowLabel } from "@/lib/tokenNumberFormat.js";
import { planDiscoveredModelAdds } from "@/settings/model-provider-section/providerModelDiscovery.js";

export function ProviderModelDiscoveryDialog({
  open,
  onOpenChange,
  loading,
  result,
  presentModelIds,
  onRetry,
  onAddSelected,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  loading: boolean;
  result: ProviderModelDiscoveryResult | null;
  presentModelIds: readonly string[];
  onRetry: () => void;
  onAddSelected: (
    steps: readonly { modelId: string; config: ModelConfigObject }[],
  ) => Promise<void>;
}) {
  const { intl } = useZCodeIntl();
  const present = useMemo(() => new Set(presentModelIds), [presentModelIds]);
  const models = useMemo((): readonly DiscoveredProviderModel[] => {
    return result?.ok === true ? result.models : [];
  }, [result]);
  const [checked, setChecked] = useState<ReadonlySet<string>>(new Set());
  const [adding, setAdding] = useState(false);
  const [addError, setAddError] = useState<string | null>(null);

  const selectableIds = useMemo(
    () => models.filter((model) => !present.has(model.id)).map((model) => model.id),
    [models, present],
  );

  // Reset the selection only when the dialog opens or a new result arrives. The parent rebuilds
  // presentModelIds on every render, so depending on selectableIds would wipe the user's choices.
  const selectableIdsRef = useRef(selectableIds);
  selectableIdsRef.current = selectableIds;
  useEffect(() => {
    if (!open) return;
    setAddError(null);
    setChecked(new Set(selectableIdsRef.current));
  }, [open, result]);

  const allSelectableChecked =
    selectableIds.length > 0 && selectableIds.every((id) => checked.has(id));

  const toggleAll = () => {
    setChecked(allSelectableChecked ? new Set() : new Set(selectableIds));
  };

  const toggleOne = (id: string, next: boolean) => {
    const updated = new Set(checked);
    if (next) updated.add(id);
    else updated.delete(id);
    setChecked(updated);
  };

  const plan = useMemo(
    () => planDiscoveredModelAdds({ presentModelIds, discovered: models, checked }),
    [presentModelIds, models, checked],
  );

  // A batch writes models one by one; closing mid-batch would hide a later failure.
  const handleOpenChange = useCallback(
    (next: boolean) => {
      if (!next && adding) return;
      onOpenChange(next);
    },
    [adding, onOpenChange],
  );

  const addSelected = useCallback(async () => {
    if (plan.length === 0) return;
    setAdding(true);
    setAddError(null);
    try {
      await onAddSelected(plan);
      onOpenChange(false);
    } catch (error) {
      setAddError(error instanceof Error ? error.message : String(error));
    } finally {
      setAdding(false);
    }
  }, [onAddSelected, onOpenChange, plan]);

  const body = (() => {
    if (loading) {
      return (
        <div className="flex items-center gap-2 text-ui-base text-foreground-subtle">
          <Spinner className="size-4" />
          {intl.formatMessage({ id: "settings.modelProvider.discovery.loading" })}
        </div>
      );
    }
    if (result && !result.ok) {
      return (
        <div className="space-y-3">
          <p role="alert" className="text-ui-base text-destructive">
            {intl.formatMessage(
              { id: "settings.modelProvider.discovery.loadError" },
              { reason: result.error },
            )}
          </p>
          <Button type="button" size="sm" variant="outline" onClick={onRetry}>
            {intl.formatMessage({ id: "settings.modelProvider.discovery.retry" })}
          </Button>
        </div>
      );
    }
    if (result?.ok && models.length === 0) {
      return (
        <p className="text-ui-base text-foreground-subtle">
          {intl.formatMessage({ id: "settings.modelProvider.discovery.empty" })}
        </p>
      );
    }
    if (!result?.ok) return null;
    return (
      <div className="flex min-w-0 flex-col gap-2">
        <label className="flex cursor-pointer items-center gap-2 px-1 text-ui-base">
          <Checkbox
            checked={allSelectableChecked}
            disabled={selectableIds.length === 0 || adding}
            onCheckedChange={() => toggleAll()}
          />
          {intl.formatMessage({ id: "settings.modelProvider.discovery.selectAll" })}
        </label>
        <div className="flex max-h-80 min-w-0 flex-col gap-1 overflow-y-auto">
          {models.map((model) => {
            const alreadyAdded = present.has(model.id);
            const rowId = `discovery-model-${model.id}`;
            const contextLabel =
              model.contextWindow !== undefined
                ? intl.formatMessage(
                    { id: "settings.modelProvider.discovery.context" },
                    { tokens: formatModelContextWindowLabel(model.contextWindow) },
                  )
                : null;
            return (
              <label
                key={model.id}
                htmlFor={rowId}
                data-testid={testId(TID_MODEL_PROVIDER_DISCOVERY_ROW, model.id)}
                className={`flex min-w-0 items-center gap-2 rounded-md px-1 py-1 text-ui-base ${
                  alreadyAdded ? "cursor-not-allowed opacity-70" : "cursor-pointer hover:bg-hover"
                }`}
              >
                <Checkbox
                  id={rowId}
                  checked={alreadyAdded || checked.has(model.id)}
                  disabled={alreadyAdded || adding}
                  onCheckedChange={(next) => toggleOne(model.id, next === true)}
                />
                <span className="min-w-0 shrink truncate font-mono text-ui-sm">{model.id}</span>
                {model.name ? (
                  <span className="min-w-0 truncate text-foreground-subtle">{model.name}</span>
                ) : null}
                {contextLabel ? (
                  <span className="ms-auto shrink-0 text-ui-sm text-foreground-subtle">
                    {contextLabel}
                  </span>
                ) : null}
                {alreadyAdded ? (
                  <span className="shrink-0 rounded-md bg-surface px-1.5 py-0.5 text-ui-sm text-foreground-subtle">
                    {intl.formatMessage({ id: "settings.modelProvider.discovery.added" })}
                  </span>
                ) : null}
              </label>
            );
          })}
        </div>
        {addError ? (
          <p role="alert" className="text-ui-sm text-destructive">
            {addError}
          </p>
        ) : null}
      </div>
    );
  })();

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent
        className="max-h-[min(40rem,calc(100vh-4rem))] max-w-lg grid-rows-[auto_minmax(0,1fr)_auto]"
        data-testid={TID_MODEL_PROVIDER_DISCOVERY_DIALOG}
        data-no-model-drag="true"
      >
        <DialogHeader>
          <DialogTitle>
            {intl.formatMessage({ id: "settings.modelProvider.discovery.title" })}
          </DialogTitle>
        </DialogHeader>
        <div className="min-h-0 overflow-y-auto">{body}</div>
        {/* While a refetch runs the previous list is hidden, so it must not be addable. */}
        {!loading && result?.ok && models.length > 0 ? (
          <DialogFooter>
            <Button
              type="button"
              variant="secondary"
              disabled={adding}
              onClick={() => onOpenChange(false)}
            >
              {intl.formatMessage({ id: "settings.modelProvider.cancel" })}
            </Button>
            <Button
              type="button"
              data-testid={TID_MODEL_PROVIDER_DISCOVERY_ADD_BUTTON}
              disabled={adding || plan.length === 0}
              onClick={() => void addSelected()}
            >
              {adding ? <Spinner className="me-1 size-3" /> : null}
              {intl.formatMessage({ id: "settings.modelProvider.discovery.addSelected" })}
            </Button>
          </DialogFooter>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
