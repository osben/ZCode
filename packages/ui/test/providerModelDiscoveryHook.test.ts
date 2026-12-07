// @vitest-environment jsdom
import { createElement } from "react";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProviderModelDiscoveryResult } from "@zcode/services";

const fake = vi.hoisted(() => ({
  discover: null as null | ((input: { baseUrl: string }) => Promise<unknown>),
}));

vi.mock("@/hooks/useWorkspaceServices.js", () => ({
  useWorkspaceServices: () => ({
    providerSettingsService: {
      discoverProviderModels: (input: { baseUrl: string }) => fake.discover!(input),
    },
  }),
}));

import { useProviderModelDiscovery } from "@/hooks/useProviderModelDiscovery.js";

let latest: ReturnType<typeof useProviderModelDiscovery> | null = null;

function Probe(props: { baseUrl: string; workspacePath?: string }) {
  latest = useProviderModelDiscovery(
    { path: props.workspacePath ?? "" },
    {
      enabled: true,
      apiType: "openai-chat-completions",
      baseUrl: props.baseUrl,
    },
  );
  return null;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  latest = null;
});

describe("useProviderModelDiscovery", () => {
  it("drops a response for an address the card no longer shows", async () => {
    vi.useFakeTimers();
    const pending: { resolve: (value: ProviderModelDiscoveryResult) => void }[] = [];
    fake.discover = () =>
      new Promise((resolve) => {
        pending.push({ resolve });
      });

    const view = render(createElement(Probe, { baseUrl: "http://old.local/v1" }));
    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(pending).toHaveLength(1);

    // The address changes while the first request is still running.
    view.rerender(createElement(Probe, { baseUrl: "http://new.local/v1" }));
    await act(async () => {
      pending[0]!.resolve({ ok: true, models: [{ id: "stale-model" }] });
    });

    expect(latest?.result).toBeNull();
  });

  it("drops a response from the previous workspace host", async () => {
    vi.useFakeTimers();
    const pending: { resolve: (value: ProviderModelDiscoveryResult) => void }[] = [];
    fake.discover = () =>
      new Promise((resolve) => {
        pending.push({ resolve });
      });
    const baseUrl = "http://127.0.0.1:9999/v1";

    const view = render(createElement(Probe, { baseUrl, workspacePath: "/local/repo" }));
    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(pending).toHaveLength(1);

    // Same address, another host: loopback now means a different machine.
    view.rerender(createElement(Probe, { baseUrl, workspacePath: "/remote/repo" }));
    await act(async () => {
      pending[0]!.resolve({ ok: true, models: [{ id: "local-model" }] });
    });

    expect(latest?.result).toBeNull();
  });
});
