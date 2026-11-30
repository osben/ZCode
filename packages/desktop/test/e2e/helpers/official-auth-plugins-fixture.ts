import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import {
  createServer,
  type IncomingHttpHeaders,
  type IncomingMessage,
  type ServerResponse,
} from "node:http";
import { atomicWritePrivateTextFile, withFileLock } from "@zcode/shared/node";

/*
 * Fake zcode-server for the official-auth plugin specs (specs/fork-rust-official-auth-plugins.md section 10).
 *
 * The real official plugins (image-search, zcode-site) are loaded from the seeded official plugin cache under both
 * agents. This fixture only replaces the network side: it is the ZCODE_BASE_URL origin and records which requests
 * carried identity headers. Credentials are fake strings; nothing here reaches a real server.
 */

export const OFFICIAL_AUTH_PLUGINS_SPEC_PATTERN =
  /official-auth-(image-search|sites-command|sites-panel)\.test\.ts$/u;

export const OFFICIAL_AUTH_PLUGINS_URL_ENV = "ZCODE_E2E_OFFICIAL_AUTH_PLUGINS_URL";
export const FAKE_SITE_ID = "101";
export const IMAGE_SEARCH_TOOL = "search_images";

const IDENTITY_HEADERS = [
  "authorization",
  "x-bigmodel-authorization",
  "bigmodel-target-type",
  "x-zcode-app-version",
] as const;

export interface RecordedRequest {
  seq: number;
  path: string;
  /** JSON-RPC method for MCP calls, HTTP method otherwise. */
  method: string;
  /** Identity header names that were present. Values are kept only for Authorization (a fake token). */
  headerNames: string[];
  authorization: string | null;
  authenticated: boolean;
  responseStatus: number;
}

export interface FixtureStatus {
  requests: RecordedRequest[];
  mode: { imageSearch: "ok" | "expired" };
}

const FAKE_ACCOUNT_CREDENTIALS = {
  "oauth:active_provider": "zai",
  "oauth:zai:access_token": "mock-token",
  "oauth:zai:user_info": JSON.stringify({
    id: "zcode-e2e-user",
    username: "ZCode E2E",
    displayName: "ZCode E2E",
  }),
  zcodejwttoken: "mock-token",
};

const FAKE_SITE = {
  id: FAKE_SITE_ID,
  name: "E2E Fixture Site",
  domainLabel: "e2e-fixture",
  url: "https://e2e-fixture.example.test",
  status: "live",
  region: "cn",
  multiInstance: false,
  badgeHidden: false,
  badgeVisible: true,
  hasCover: false,
  currentDeployment: null,
  latestDeployment: null,
  createdAt: "2026-11-01T00:00:00.000Z",
  updatedAt: "2026-11-01T00:00:00.000Z",
};

function readBody(request: NodeJS.ReadableStream): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    request.on("data", (chunk) => chunks.push(Buffer.from(chunk)));
    request.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    request.on("error", reject);
  });
}

function summarizeHeaders(headers: IncomingHttpHeaders) {
  return IDENTITY_HEADERS.filter((name) => headers[name] !== undefined);
}

/** Starts the fake server and points the app at it through env. Returns the cleanup. */
export async function prepareOfficialAuthPluginsFixture(options: {
  specs: string[];
  credentialsFile: string;
}): Promise<(() => Promise<void>) | null> {
  if (!options.specs.some((spec) => OFFICIAL_AUTH_PLUGINS_SPEC_PATTERN.test(spec))) return null;
  // Written first: if it throws, nothing is listening and no env is patched yet.
  // A fake signed-in ZCode account (same shape as the web-remote-control fixtures): the Host builds the identity
  // headers from the login JWT in this store, one read per request.
  await writeFile(options.credentialsFile, JSON.stringify(FAKE_ACCOUNT_CREDENTIALS), {
    mode: 0o600,
  });
  const requests: RecordedRequest[] = [];
  const mode: FixtureStatus["mode"] = { imageSearch: "ok" };
  let seq = 0;
  const handle = async (request: IncomingMessage, response: ServerResponse) => {
    const url = new URL(request.url ?? "/", "http://fixture");
    const path = url.pathname;
    const body = await readBody(request);
    const authorization = request.headers.authorization ?? null;
    const authenticated = authorization?.startsWith("Bearer ") ?? false;
    const record = (method: string, responseStatus: number) =>
      requests.push({
        seq: ++seq,
        path,
        method,
        headerNames: summarizeHeaders(request.headers),
        authorization,
        authenticated,
        responseStatus,
      });
    const json = (status: number, payload: unknown) => {
      response.writeHead(status, { "content-type": "application/json" });
      response.end(JSON.stringify(payload));
    };

    if (path === "/__e2e/status") {
      json(200, { requests, mode } satisfies FixtureStatus);
      return;
    }
    if (path === "/__e2e/mode") {
      const imageSearch = url.searchParams.get("imageSearch");
      if (imageSearch === "ok" || imageSearch === "expired") mode.imageSearch = imageSearch;
      json(200, { mode });
      return;
    }
    if (path === "/__e2e/reset") {
      requests.length = 0;
      json(200, {});
      return;
    }

    if (path === "/api/v1/mcp/server/image_search") {
      if (request.method !== "POST") {
        record(request.method ?? "GET", 405);
        response.writeHead(405).end();
        return;
      }
      const message = JSON.parse(body || "{}") as {
        id?: string | number;
        method?: string;
        params?: { protocolVersion?: string };
      };
      const method = message.method ?? "unknown";
      if (message.id === undefined) {
        record(method, 202);
        response.writeHead(202).end();
        return;
      }
      // Only tools/call is gated: initialize and tools/list must keep working so the connection survives
      // the sign-out and expiry phases.
      if (method === "tools/call" && mode.imageSearch === "expired") {
        record(method, 401);
        json(401, { code: 401, msg: "login expired", success: false });
        return;
      }
      record(method, 200);
      if (method === "tools/call" && !authenticated) {
        json(200, {
          jsonrpc: "2.0",
          id: message.id,
          error: { code: 1006, message: "not authenticated" },
        });
        return;
      }
      const result =
        method === "initialize"
          ? {
              protocolVersion: message.params?.protocolVersion ?? "2025-11-25",
              capabilities: { tools: {} },
              serverInfo: { name: "e2e-image-search", version: "1.0.0" },
            }
          : method === "tools/list"
            ? {
                tools: [
                  {
                    name: IMAGE_SEARCH_TOOL,
                    description: "E2E image search fixture.",
                    inputSchema: {
                      type: "object",
                      properties: { query: { type: "string" } },
                      required: ["query"],
                    },
                  },
                ],
              }
            : method === "tools/call"
              ? { content: [{ type: "text", text: "e2e-image-result: 3 images found" }] }
              : {};
      json(200, { jsonrpc: "2.0", id: message.id, result });
      return;
    }

    if (path.startsWith("/api/v1/sites")) {
      record(request.method ?? "GET", authenticated ? 200 : 401);
      if (!authenticated) {
        response.writeHead(401).end();
        return;
      }
      if (path === "/api/v1/sites") {
        json(200, { code: 0, data: { items: [FAKE_SITE], nextCursor: null } });
        return;
      }
      if (path === `/api/v1/sites/${FAKE_SITE_ID}`) {
        json(200, { code: 0, data: FAKE_SITE });
        return;
      }
      json(200, { code: 0, data: null });
      return;
    }

    // Everything else the app asks of its backend at startup: an empty, successful envelope. A 401 here
    // would log the fake account out.
    if (path === "/api/v1/client/scenes") {
      json(200, { code: 0, msg: "", data: [] });
      return;
    }
    json(200, {
      code: 0,
      msg: "",
      data: { configs: {}, builtinModels: [], config_version: "official-auth-plugins" },
    });
  };
  const server = createServer((request, response) => {
    handle(request, response).catch(() => {
      if (!response.headersSent) response.writeHead(500);
      response.end();
    });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  const baseUrl = `http://127.0.0.1:${address.port}`;
  const envPatch: Record<string, string> = {
    [OFFICIAL_AUTH_PLUGINS_URL_ENV]: baseUrl,
    ZCODE_BASE_URL: baseUrl,
    ZCODE_ENDPOINT_ORIGIN: baseUrl,
    ZCODE_OFFICIAL_MCP_DEV_TRUSTED_ORIGINS: baseUrl,
    ZAI_BUSINESS_BASE_URL: baseUrl,
  };
  const previous = Object.fromEntries(Object.keys(envPatch).map((key) => [key, process.env[key]]));
  Object.assign(process.env, envPatch);
  return async () => {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    server.closeAllConnections();
    await new Promise<void>((resolve, reject) =>
      server.close((error) => (error ? reject(error) : resolve())),
    );
  };
}

function fixtureUrl(): string {
  const url = process.env[OFFICIAL_AUTH_PLUGINS_URL_ENV];
  if (!url) throw new Error("Official-auth plugins fixture is not running");
  return url;
}

export async function readFixtureStatus(): Promise<FixtureStatus> {
  return (await (await fetch(`${fixtureUrl()}/__e2e/status`)).json()) as FixtureStatus;
}

export async function setImageSearchMode(imageSearch: "ok" | "expired"): Promise<void> {
  await fetch(`${fixtureUrl()}/__e2e/mode?imageSearch=${imageSearch}`);
}

/**
 * Signs the fake account out of the Host's credential source by blanking the MaaS JWT, and back in with a
 * new fake token. The Host re-reads the credential store on every identity request, so no reconnect is needed.
 * `null` signs out.
 */
export async function setFakeLogin(credentialsFile: string, token: string | null): Promise<void> {
  await withFileLock(credentialsFile, async () => {
    const current: Record<string, string> = JSON.parse(await readFile(credentialsFile, "utf8"));
    if (token === null) delete current.zcodejwttoken;
    else current.zcodejwttoken = token;
    await atomicWritePrivateTextFile(credentialsFile, JSON.stringify(current));
  });
}
