import { describe, expect, it } from "vitest";
import {
  buildChatGptPlanModelCatalogCredentialKey,
  parseChatGptPlanModelCatalogRecord,
  parseChatGptPlanModelsResponse,
  serializeChatGptPlanModelCatalog,
} from "../src/oauth.js";

const ACCOUNT = "0123456789abcdef";

describe("ChatGPT plan model catalog", () => {
  it("keys the record under the fork prefix next to the account slot", () => {
    expect(buildChatGptPlanModelCatalogCredentialKey(ACCOUNT)).toBe(
      `fork_chatgpt-plan:${ACCOUNT}:models`,
    );
    expect(() => buildChatGptPlanModelCatalogCredentialKey("bad key")).toThrow();
  });

  it("keeps listed models in server order with the optional fields it understands", () => {
    const models = parseChatGptPlanModelsResponse({
      models: [
        {
          slug: "gpt-6.2-sol",
          display_name: "GPT-6.2 Sol",
          visibility: "list",
          context_window: 500000,
          default_reasoning_level: "low",
          supported_reasoning_levels: [
            { effort: "low", description: "x" },
            { effort: "medium" },
            { effort: "ultra" },
          ],
          priority: 1,
        },
        { slug: "gpt-reserve", visibility: "hide" },
        { slug: "gpt-6-luna", visibility: "list" },
        { slug: "gpt-6-luna", visibility: "list", display_name: "dup" },
        { slug: "", visibility: "list" },
        "junk",
      ],
    });
    expect(models).toEqual([
      {
        slug: "gpt-6.2-sol",
        displayName: "GPT-6.2 Sol",
        contextWindow: 500000,
        reasoningLevels: ["low", "medium", "ultra"],
        defaultReasoningLevel: "low",
      },
      { slug: "gpt-6-luna" },
    ]);
  });

  it("drops a default level the model does not list and invalid level entries", () => {
    expect(
      parseChatGptPlanModelsResponse({
        models: [
          {
            slug: "m",
            visibility: "list",
            context_window: -1,
            default_reasoning_level: "max",
            supported_reasoning_levels: [{ effort: "low" }, { effort: "low" }, { effort: 3 }, {}],
          },
        ],
      }),
    ).toEqual([{ slug: "m", reasoningLevels: ["low"] }]);
  });

  it("rejects bodies without listed models", () => {
    expect(parseChatGptPlanModelsResponse(null)).toBeUndefined();
    expect(parseChatGptPlanModelsResponse({ data: [] })).toBeUndefined();
    expect(parseChatGptPlanModelsResponse({ models: [] })).toBeUndefined();
    expect(
      parseChatGptPlanModelsResponse({ models: [{ slug: "x", visibility: "hide" }] }),
    ).toBeUndefined();
  });

  it("round-trips the record and treats a broken record as absent", () => {
    const models = [{ slug: "gpt-6.1-sol", reasoningLevels: ["low", "max"] }];
    const raw = serializeChatGptPlanModelCatalog(models);
    expect(JSON.parse(raw)).toEqual({ version: 1, models });
    expect(parseChatGptPlanModelCatalogRecord(raw)).toEqual(models);
    expect(parseChatGptPlanModelCatalogRecord(null)).toBeUndefined();
    expect(parseChatGptPlanModelCatalogRecord("{not json")).toBeUndefined();
    expect(parseChatGptPlanModelCatalogRecord('{"version":2,"models":[]}')).toBeUndefined();
    expect(parseChatGptPlanModelCatalogRecord('{"version":1,"models":[]}')).toBeUndefined();
  });
});
