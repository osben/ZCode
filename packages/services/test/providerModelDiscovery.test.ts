import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  buildProviderModelsRequestHeaders,
  discoverProviderModels,
  joinProviderModelsUrl,
  parseProviderModelsPayload,
} from "../src/model-provider/providerModelDiscovery.js";

const info = vi.fn();

vi.mock("../src/logger/serviceLogger.js", () => ({
  createServiceLogger: () => ({ debug: vi.fn(), info, warn: vi.fn(), error: vi.fn() }),
}));

const LLAMA_SWAP_QWEN = {
  id: "qwen3.6-35b",
  object: "model",
  owned_by: "llama-swap",
  name: "Qwen3.6 35B-A3B (Kapitsa), main coder",
  context_length: 262144,
  meta: { llamaswap: { type: "model" }, n_ctx: 262144 },
};

const LLAMA_SWAP_DREX = { id: "drex", object: "model", name: "Drex" };

type Route = () => unknown;

function fakeFetch(
  routes: Record<string, Route>,
  onRequest?: (url: string, init?: RequestInit) => void,
) {
  return vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input);
    onRequest?.(url, init);
    const route = routes[url];
    if (!route) return new Response("not found", { status: 404 });
    const body = route();
    if (body instanceof Error) throw body;
    return new Response(JSON.stringify(body), { status: 200 });
  }) as unknown as typeof globalThis.fetch;
}

describe("joinProviderModelsUrl", () => {
  it("joins without trailing slash and adds /models", () => {
    expect(joinProviderModelsUrl("http://127.0.0.1:9999/v1")).toBe(
      "http://127.0.0.1:9999/v1/models",
    );
    expect(joinProviderModelsUrl("http://127.0.0.1:9999/v1/")).toBe(
      "http://127.0.0.1:9999/v1/models",
    );
  });

  it("reads a scheme-less loopback address as http", () => {
    expect(joinProviderModelsUrl("127.0.0.1:9999/v1")).toBe("http://127.0.0.1:9999/v1/models");
    expect(joinProviderModelsUrl("localhost:8080")).toBe("http://localhost:8080/models");
    expect(joinProviderModelsUrl("[::1]:8080/v1")).toBe("http://[::1]:8080/v1/models");
  });

  it("refuses a scheme-less remote address so a key never goes out over plain http", () => {
    expect(joinProviderModelsUrl("api.example.com/v1")).toBeNull();
    expect(joinProviderModelsUrl("192.168.1.50:9999/v1")).toBeNull();
  });
});

describe("buildProviderModelsRequestHeaders", () => {
  it("adds OpenAI bearer when a key is present", () => {
    expect(buildProviderModelsRequestHeaders("openai-chat-completions", "sk-test")).toEqual({
      accept: "application/json",
      authorization: "Bearer sk-test",
    });
  });

  it("adds Anthropic headers when a key is present", () => {
    expect(buildProviderModelsRequestHeaders("anthropic-messages", "sk-ant")).toMatchObject({
      accept: "application/json",
      "x-api-key": "sk-ant",
      authorization: "Bearer sk-ant",
      "anthropic-version": "2023-06-01",
    });
  });

  it("omits auth without a key", () => {
    expect(buildProviderModelsRequestHeaders("openai-chat-completions")).toEqual({
      accept: "application/json",
    });
  });
});

describe("parseProviderModelsPayload", () => {
  it("parses OpenAI data array with llama-swap and vLLM fields", () => {
    expect(
      parseProviderModelsPayload({
        data: [
          LLAMA_SWAP_QWEN,
          LLAMA_SWAP_DREX,
          { id: "vllm-1", max_model_len: 8192 },
          { id: "dup", name: "A" },
          { id: "dup", name: "B" },
          { name: "ollama-only-name" },
        ],
      }),
    ).toEqual([
      {
        id: "qwen3.6-35b",
        name: "Qwen3.6 35B-A3B (Kapitsa), main coder",
        contextWindow: 262144,
      },
      { id: "drex", name: "Drex" },
      { id: "vllm-1", contextWindow: 8192 },
      { id: "dup", name: "A" },
      { id: "ollama-only-name" },
    ]);
  });

  it("reads meta.n_ctx when it is the only context field", () => {
    expect(parseProviderModelsPayload({ data: [{ id: "m", meta: { n_ctx: 32768 } }] })).toEqual([
      { id: "m", contextWindow: 32768 },
    ]);
  });

  it("reads models array and nested context fields", () => {
    expect(
      parseProviderModelsPayload({
        models: [
          {
            id: "m1",
            top_provider: { context_length: 4096 },
          },
        ],
      }),
    ).toEqual([{ id: "m1", contextWindow: 4096 }]);
  });

  it("returns null without a model array", () => {
    expect(parseProviderModelsPayload({ object: "list" })).toBeNull();
  });
});

describe("discoverProviderModels", () => {
  beforeEach(() => {
    info.mockClear();
  });

  it("lists models from the joined URL", async () => {
    const base = "http://127.0.0.1:9999/v1";
    const fetch = fakeFetch({
      [`${base}/models`]: () => ({ data: [LLAMA_SWAP_QWEN, LLAMA_SWAP_DREX] }),
    });
    const result = await discoverProviderModels(
      { apiType: "openai-chat-completions", baseUrl: `${base}/`, apiKey: "k" },
      { fetch },
    );
    expect(result).toEqual({
      ok: true,
      models: [
        {
          id: "qwen3.6-35b",
          name: "Qwen3.6 35B-A3B (Kapitsa), main coder",
          contextWindow: 262144,
        },
        { id: "drex", name: "Drex" },
      ],
    });
  });

  it("refuses redirects so the api key never reaches another origin", async () => {
    let redirect: RequestRedirect | undefined;
    const fetch = fakeFetch(
      { "https://api.example.com/v1/models": () => ({ data: [] }) },
      (_url, init) => {
        redirect = init?.redirect;
      },
    );
    await discoverProviderModels(
      { apiType: "anthropic-messages", baseUrl: "https://api.example.com/v1", apiKey: "secret" },
      { fetch },
    );
    expect(redirect).toBe("error");
  });

  it("follows Anthropic pagination with after_id", async () => {
    const base = "https://api.example.com/v1";
    const fetch = fakeFetch({
      [`${base}/models`]: () => ({ data: [{ id: "a" }], has_more: true, last_id: "a" }),
      [`${base}/models?after_id=a&limit=1000`]: () => ({
        data: [{ id: "b" }],
        has_more: false,
        last_id: "b",
      }),
    });
    expect(
      await discoverProviderModels(
        { apiType: "anthropic-messages", baseUrl: base, apiKey: "k" },
        { fetch },
      ),
    ).toEqual({ ok: true, models: [{ id: "a" }, { id: "b" }] });
  });

  it("reports a list longer than 10 pages instead of returning part of it", async () => {
    let calls = 0;
    const fetch = vi.fn(async () => {
      calls += 1;
      return new Response(
        JSON.stringify({ data: [{ id: `m${calls}` }], has_more: true, last_id: `m${calls}` }),
        { status: 200 },
      );
    }) as unknown as typeof globalThis.fetch;
    const result = await discoverProviderModels(
      { apiType: "anthropic-messages", baseUrl: "https://api.example.com/v1" },
      { fetch },
    );
    expect(calls).toBe(10);
    expect(result).toEqual({ ok: false, error: "too many models" });
  });

  it("passes a timeout signal to every request", async () => {
    let signal: AbortSignal | null | undefined;
    const fetch = fakeFetch(
      { "http://localhost/v1/models": () => ({ data: [] }) },
      (_url, init) => {
        signal = init?.signal;
      },
    );
    await discoverProviderModels(
      { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1" },
      { fetch },
    );
    expect(signal).toBeInstanceOf(AbortSignal);
  });

  it("never returns or logs a raw fetch error message", async () => {
    const secret = "sk-line\nbreak";
    const fetch = vi.fn(async () => {
      throw new TypeError(`Headers.append: "Bearer ${secret}" is an invalid header value.`);
    }) as unknown as typeof globalThis.fetch;
    const result = await discoverProviderModels(
      { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1", apiKey: secret },
      { fetch },
    );
    expect(result).toEqual({ ok: false, error: "request failed" });
    expect(JSON.stringify(info.mock.calls)).not.toContain("sk-line");
  });

  it("reports HTTP status errors", async () => {
    const fetch = vi.fn(
      async () => new Response("nope", { status: 503 }),
    ) as unknown as typeof fetch;
    const result = await discoverProviderModels(
      { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1" },
      { fetch },
    );
    expect(result).toEqual({ ok: false, error: "HTTP 503" });
  });

  it("reports timed out", async () => {
    const fetch = vi.fn(async () => {
      throw Object.assign(new Error("aborted"), { name: "TimeoutError" });
    }) as unknown as typeof fetch;
    expect(
      await discoverProviderModels(
        { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1" },
        { fetch },
      ),
    ).toEqual({ ok: false, error: "timed out" });
  });

  it("reports network error codes", async () => {
    const refused = Object.assign(new TypeError("fetch failed"), {
      cause: { code: "ECONNREFUSED" },
    });
    const fetch = vi.fn(async () => {
      throw refused;
    }) as unknown as typeof fetch;
    expect(
      await discoverProviderModels(
        { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1" },
        { fetch },
      ),
    ).toEqual({ ok: false, error: "ECONNREFUSED" });
  });

  it("reports invalid address without fetching", async () => {
    const fetch = vi.fn() as unknown as typeof fetch;
    expect(
      await discoverProviderModels(
        { apiType: "openai-chat-completions", baseUrl: "ftp://x" },
        { fetch },
      ),
    ).toEqual({ ok: false, error: "invalid address" });
    expect(fetch).not.toHaveBeenCalled();
  });

  it("reports invalid response for bad JSON or shape", async () => {
    const fetch = vi.fn(
      async () => new Response("not json", { status: 200 }),
    ) as unknown as typeof fetch;
    expect(
      await discoverProviderModels(
        { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1" },
        { fetch },
      ),
    ).toEqual({ ok: false, error: "invalid response" });
  });

  it("reports invalid response for valid JSON without a model array", async () => {
    const fetch = fakeFetch({ "http://localhost/v1/models": () => ({ object: "list" }) });
    expect(
      await discoverProviderModels(
        { apiType: "openai-chat-completions", baseUrl: "http://localhost/v1" },
        { fetch },
      ),
    ).toEqual({ ok: false, error: "invalid response" });
  });

  it("never logs the address or api key", async () => {
    const secret = "super-secret-key";
    const base = "http://192.168.1.50:9999/v1";
    const fetch = fakeFetch({ [`${base}/models`]: () => ({ data: [] }) });
    await discoverProviderModels(
      { apiType: "openai-chat-completions", baseUrl: base, apiKey: secret },
      { fetch },
    );
    const logged = JSON.stringify(info.mock.calls);
    expect(logged).not.toContain(secret);
    expect(logged).not.toContain("192.168.1.50");
  });
});
