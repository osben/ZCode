import { describe, expect, it } from "vitest";
import {
  planDiscoveredModelAdds,
  shouldAutoDiscover,
} from "@/settings/model-provider-section/providerModelDiscovery.js";

describe("shouldAutoDiscover", () => {
  it("runs only for empty custom api-key providers with a base URL", () => {
    expect(
      shouldAutoDiscover({
        templateId: undefined,
        baseUrl: "http://127.0.0.1:9999/v1",
        modelCount: 0,
        isApiKeyProvider: true,
      }),
    ).toBe(true);
    expect(
      shouldAutoDiscover({
        templateId: "openai",
        baseUrl: "http://127.0.0.1:9999/v1",
        modelCount: 0,
        isApiKeyProvider: true,
      }),
    ).toBe(false);
    expect(
      shouldAutoDiscover({
        baseUrl: "http://127.0.0.1:9999/v1",
        modelCount: 1,
        isApiKeyProvider: true,
      }),
    ).toBe(false);
    expect(
      shouldAutoDiscover({
        baseUrl: "  ",
        modelCount: 0,
        isApiKeyProvider: true,
      }),
    ).toBe(false);
    expect(
      shouldAutoDiscover({
        baseUrl: "http://localhost/v1",
        modelCount: 0,
        isApiKeyProvider: false,
      }),
    ).toBe(false);
  });
});

describe("planDiscoveredModelAdds", () => {
  const discovered = [
    { id: "a", contextWindow: 100 },
    { id: "b" },
    { id: "c", contextWindow: 200 },
  ] as const;

  it("keeps server order, skips present models, and only includes checked ids", () => {
    expect(
      planDiscoveredModelAdds({
        presentModelIds: ["b"],
        discovered,
        checked: new Set(["a", "b", "c"]),
      }),
    ).toEqual([
      { modelId: "a", config: { properties: { contextWindow: 100 } } },
      { modelId: "c", config: { properties: { contextWindow: 200 } } },
    ]);
  });

  it("omits contextWindow when the server did not report it", () => {
    expect(
      planDiscoveredModelAdds({
        presentModelIds: [],
        discovered: [{ id: "plain" }],
        checked: new Set(["plain"]),
      }),
    ).toEqual([{ modelId: "plain", config: {} }]);
  });
});
