import { afterEach, describe, expect, it, vi } from "vitest";
import type { Logger } from "@zcode/contracts";
import { toWellFormedModelRequest } from "../src/model/runner.js";
import type { AiSdkModelTextRequest } from "../src/model/runner-runtime.js";
import { TestAiSdkModelAdapter, TestProviderConfigFixture } from "./test-provider-config.js";
import { executeAdapterGenerateText, executeAdapterStreamText } from "./test-adapter-model.js";

afterEach(() => vi.unstubAllGlobals());

const LONE = "\uD800";

function buildRequest(bad: boolean): AiSdkModelTextRequest {
  const s = (text: string) => (bad ? `${text}${LONE}` : text);
  return {
    providerId: "fixture" as never,
    modelId: "model-a" as never,
    messages: [{ role: "user", content: s("hello ") }],
    tools: [
      {
        name: "lookup",
        description: s("find a thing "),
        inputSchema: {
          type: "object",
          properties: { q: { type: "string", description: s("query ") } },
        },
      },
    ],
    responseJsonSchema: { type: "object", description: s("answer ") },
    metadata: { querySource: "main_turn", sessionId: "sess_1" },
  } as AiSdkModelTextRequest;
}

function fakeLogger() {
  const warn = vi.fn();
  const logger = { debug: vi.fn(), info: vi.fn(), warn, error: vi.fn(), child: () => logger };
  return { logger: logger as unknown as Logger, warn };
}

describe("toWellFormedModelRequest", () => {
  it("returns the same object for a clean request and logs nothing", () => {
    const request = buildRequest(false);
    const { logger, warn } = fakeLogger();
    expect(toWellFormedModelRequest(request, logger)).toBe(request);
    expect(warn).not.toHaveBeenCalled();
  });

  it("replaces lone surrogates in messages, tools and schema without mutating the input", () => {
    const request = buildRequest(true);
    const snapshot = structuredClone(request);
    const { logger, warn } = fakeLogger();
    const out = toWellFormedModelRequest(request, logger);

    expect(out).not.toBe(request);
    expect(request).toEqual(snapshot);
    const serialized = JSON.stringify(out);
    expect(serialized).not.toMatch(/\\ud800/i);
    expect(out.messages[0]).toEqual({ role: "user", content: "hello �" });
    expect(out.tools?.[0]?.description).toBe("find a thing �");
    expect(JSON.stringify(out.tools?.[0]?.inputSchema)).toContain("query �");
    expect(out.responseJsonSchema).toEqual({ type: "object", description: "answer �" });
    // Untouched fields keep their identity.
    expect(out.metadata).toBe(request.metadata);
    expect(warn).toHaveBeenCalledTimes(1);
    expect(warn).toHaveBeenCalledWith(
      "Model request contained unpaired UTF-16 surrogates; replaced with U+FFFD",
      { event: "model.request.lone_surrogate_sanitized", querySource: "main_turn", replacedStrings: 4 },
    );
  });

  it("keeps valid surrogate pairs and tolerates cycles", () => {
    const cyclic: Record<string, unknown> = { text: "ok \u{1F600}" };
    cyclic.self = cyclic;
    const request = { ...buildRequest(false), responseJsonSchema: cyclic } as never;
    expect(toWellFormedModelRequest(request)).toBe(request);
  });
});

describe.each(["anthropic", "openai-compatible"] as const)("%s wire body", (kind) => {
  it.each([false, true])("sends a well-formed body, streaming=%s", async (streaming) => {
    const bodies: string[] = [];
    vi.stubGlobal("fetch", (async (input: RequestInfo | URL, init?: RequestInit) => {
      bodies.push(await new Request(input, init).text());
      return Response.json(
        { type: "error", error: { type: "invalid_request_error", message: "captured" } },
        { status: 400 },
      );
    }) as typeof fetch);
    const registry = new TestProviderConfigFixture({
      env: {},
      providers: {
        fixture: { kind, apiKey: "fake-key", baseURL: "https://provider.example.test/v1" },
      },
    });
    const adapter = new TestAiSdkModelAdapter({
      registry,
      retry: { baseDelayMs: 0, maxDelayMs: 0, jitter: false, maxAttempts: 1 },
    });
    const request = buildRequest(true);
    const send = async () => {
      if (streaming) {
        for await (const _event of executeAdapterStreamText(adapter, request)) {
          // Drain until the captured provider error.
        }
      } else {
        await executeAdapterGenerateText(adapter, request);
      }
    };
    await expect(send()).rejects.toThrow();
    expect(bodies).toHaveLength(1);
    expect(bodies[0]).not.toMatch(/\\ud800/i);
    expect(bodies[0]).toContain("hello �");
    expect(bodies[0]).toContain("find a thing �");
  });
});
