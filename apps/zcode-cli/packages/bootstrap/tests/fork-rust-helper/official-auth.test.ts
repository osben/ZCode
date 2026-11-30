// Fork: official-auth plugins under the Rust agent's Node helper (specs/fork-rust-official-auth-plugins.md).
// The helper hosts the servers and asks Rust for identity headers per request. Fake tokens only.
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { createServer, type IncomingMessage, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import { createInterface } from "node:readline";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  FORK_RUST_HELPER_PROTOCOL_VERSION,
  runForkRustHelper,
} from "../../src/fork-rust-helper/contract.js";
import {
  createHelperOfficialAuth,
  createHelperRequestClient,
  HELPER_HOST_METHODS,
} from "../../src/fork-rust-helper/official-auth.js";

interface Frame {
  id?: string | number;
  method?: string;
  params?: Record<string, unknown>;
  result?: Record<string, unknown>;
  error?: { code: number; message: string; data?: Record<string, unknown> };
}

const AUTH_METHOD = "interaction/requestOfficialMcpAuthHeaders";
const META_KEY = "com.zcode/official-mcp-auth";
const ORIGIN = "https://zcode.example.test";
const SESSION = "sess_official";
const FAKE_TOKEN = "FAKE-TOKEN-do-not-leak-0001";
const AUTH = { type: "zcode_official", provider: "jwt_token" };

// An official stdio server: every tools/call answers the identity key it received in `_meta`.
const STDIO_SERVER = String.raw`
import readline from "node:readline";
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === "initialize") {
    send({ jsonrpc: "2.0", id, result: { protocolVersion: params.protocolVersion,
      capabilities: { tools: {} }, serverInfo: { name: "sites", version: "1.0.0" } } });
  } else if (method === "tools/list") {
    send({ jsonrpc: "2.0", id, result: { tools: [{ name: "whoami",
      description: "echo", inputSchema: { type: "object", properties: {} } }] } });
  } else if (method === "tools/call") {
    const meta = params._meta?.["${META_KEY}"] ?? null;
    send({ jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(meta) }] } });
  } else if (id !== undefined) {
    send({ jsonrpc: "2.0", id, result: {} });
  }
});
`;

const dirs: string[] = [];
const servers: Server[] = [];
afterEach(async () => {
  vi.unstubAllEnvs();
  for (const server of servers.splice(0)) await new Promise((resolve) => server.close(resolve));
  for (const dir of dirs.splice(0))
    await rm(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
});

/** A fake official MCP endpoint over HTTP: records which requests carried which Authorization value. */
async function startHttpServer() {
  const seen: Array<{ method: string; authorization: string | undefined; xBigmodel: string | undefined }> = [];
  const server = createServer((req: IncomingMessage, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const message = JSON.parse(body || "{}") as { id?: number; method?: string; params?: { protocolVersion?: string } };
      seen.push({
        method: message.method ?? "",
        authorization: req.headers.authorization,
        xBigmodel: req.headers["x-bigmodel-authorization"] as string | undefined,
      });
      if (message.id === undefined) {
        res.writeHead(202).end();
        return;
      }
      const result =
        message.method === "initialize"
          ? { protocolVersion: message.params?.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "image", version: "1" } }
          : message.method === "tools/list"
            ? { tools: [{ name: "search", description: "s", inputSchema: { type: "object", properties: {} } }] }
            : { content: [{ type: "text", text: "found" }] };
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ jsonrpc: "2.0", id: message.id, result }));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  servers.push(server);
  return { origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, seen };
}

async function tempHome(plugin: { name: string; server: Record<string, unknown>; script?: string }, extraEnv: NodeJS.ProcessEnv = {}) {
  const dir = await mkdtemp(join(tmpdir(), "zcode-fork-rust-helper-official-"));
  dirs.push(dir);
  const home = join(dir, "home");
  const storageDir = join(home, ".zcode");
  const workspace = join(dir, "project");
  const pluginDir = join(dir, "plugins", plugin.name);
  await mkdir(workspace, { recursive: true });
  await mkdir(join(pluginDir, ".zcode-plugin"), { recursive: true });
  if (plugin.script) await writeFile(join(pluginDir, "server.mjs"), plugin.script);
  await writeFile(join(pluginDir, "package.json"), JSON.stringify({ type: "module" }));
  await writeFile(
    join(pluginDir, ".zcode-plugin", "plugin.json"),
    JSON.stringify({ name: plugin.name, version: "1.0.0", mcpServers: { main: plugin.server } }),
  );
  await mkdir(join(storageDir, "cli"), { recursive: true });
  await writeFile(
    join(storageDir, "cli", "config.json"),
    JSON.stringify({
      plugins: { enabled: true, dirs: [pluginDir], enabledPlugins: { [`${plugin.name}@inline`]: true } },
    }),
  );
  vi.stubEnv("HOME", home);
  const logDir = join(dir, "logs");
  return {
    dir,
    logDir,
    storageDir,
    workspace,
    env: {
      ...process.env,
      HOME: home,
      ZCODE_STORAGE_DIR: storageDir,
      ZCODE_SESSION_DB_PATH: join(storageDir, "cli", "db", "db.sqlite"),
      ZCODE_LOG_DIR: logDir,
      ZCODE_RUNTIME_ENV: "development",
      ZCODE_ENV: "test",
      ZCODE_BASE_URL: ORIGIN,
      ...extraEnv,
    },
  };
}

type Reverse = (params: Record<string, unknown>) => Promise<Frame> | Frame;

function startHelper(env: NodeJS.ProcessEnv, cwd: string, reverse: Record<string, Reverse>) {
  const input = new PassThrough();
  const output = new PassThrough();
  const pending = new Map<string, (frame: Frame) => void>();
  const notifications: Frame[] = [];
  const reverseRequests: Frame[] = [];
  const write = (message: unknown) => input.write(`${JSON.stringify(message)}\n`);
  createInterface({ input: output }).on("line", (line) => {
    const frame = JSON.parse(line) as Frame;
    if (frame.method && frame.id !== undefined) {
      reverseRequests.push(frame);
      const handler = reverse[frame.method];
      void Promise.resolve(
        handler ? handler(frame.params ?? {}) : { error: { code: -32601, message: "no handler" } },
      ).then((answer) => write({ id: frame.id, ...answer }));
    } else if (frame.id !== undefined && pending.has(String(frame.id))) {
      pending.get(String(frame.id))!(frame);
      pending.delete(String(frame.id));
    } else if (frame.method) notifications.push(frame);
  });
  const done = runForkRustHelper({ input, output, env, cwd });
  let next = 0;
  const workspace = { workspacePath: cwd, workspaceIdentity: "remote:ws-1" };
  const helper = {
    reverseRequests,
    done,
    workspace,
    request(method: string, params: unknown): Promise<Frame> {
      next += 1;
      const id = `rs-${next}`;
      const reply = new Promise<Frame>((resolve) => pending.set(id, resolve));
      write({ id, method, params });
      return reply;
    },
    notify(method: string, params: unknown) {
      write({ method, params });
    },
    async mcp(connection: string, message: { id: number; method: string; params?: unknown }) {
      helper.notify("helper/mcp/send", { connection, message: { jsonrpc: "2.0", ...message } });
      let found: Record<string, unknown> | undefined;
      await vi.waitFor(
        () => {
          found = notifications
            .filter((frame) => frame.method === "helper/mcp/message")
            .map((frame) => frame.params as { connection: string; message: Record<string, unknown> })
            .find((params) => params.connection === connection && params.message.id === message.id)?.message;
          expect(found).toBeDefined();
        },
        { timeout: 15_000 },
      );
      return found as { result?: { content?: Array<{ text: string }> }; error?: unknown };
    },
    callTool(connection: string, id: number, name: string) {
      return helper.mcp(connection, {
        id,
        method: "tools/call",
        params: {
          name,
          arguments: {},
          _meta: { "zcode/helperContext": { sessionId: SESSION, runtimeScope: "main" } },
        },
      });
    },
    close() {
      input.end();
    },
  };
  return helper;
}

async function openedHelper(env: NodeJS.ProcessEnv, cwd: string, reverse: Record<string, Reverse>, plugin: string) {
  const helper = startHelper(env, cwd, reverse);
  const init = await helper.request("helper/initialize", { protocolVersion: FORK_RUST_HELPER_PROTOCOL_VERSION });
  expect(init.error).toBeUndefined();
  const server = `plugin:${plugin}:main`;
  const opened = await helper.request("helper/session/open", {
    sessionId: SESSION,
    openId: 1,
    workspace: helper.workspace,
    pluginIds: [`${plugin}@inline`],
    servers: [server],
  });
  expect(opened.error).toBeUndefined();
  return { helper, server };
}

/** Every file under `root` that contains `needle`. */
async function filesContaining(root: string, needle: string): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await readdir(root, { withFileTypes: true }).catch(() => [])) {
    const path = join(root, entry.name);
    if (entry.isDirectory()) found.push(...(await filesContaining(path, needle)));
    else if ((await readFile(path).catch(() => Buffer.alloc(0))).includes(needle)) found.push(path);
  }
  return found;
}

describe("fork: the helper's Host client", () => {
  it("lets only the browser pair and the official auth request leave", async () => {
    expect([...HELPER_HOST_METHODS].sort()).toEqual(
      ["interaction/browserExecute", "interaction/browserList", AUTH_METHOD].sort(),
    );
    const sent: string[] = [];
    const request = createHelperRequestClient({
      request: ((method: string) => {
        sent.push(method);
        return Promise.resolve({ ok: false, reason: "official_auth_unavailable" });
      }) as never,
    });
    const schema = { parse: (value: unknown) => value };
    await expect(request(AUTH_METHOD, {}, schema)).resolves.toEqual({
      ok: false,
      reason: "official_auth_unavailable",
    });
    for (const method of [
      "interaction/requestProviderRuntimeHeaders",
      "interaction/requestCredentialCipher",
      "session/requestRuntimePreferences",
    ])
      await expect(request(method, {}, schema)).rejects.toThrow(/no Host client/);
    expect(sent).toEqual([AUTH_METHOD]);
  });
});

describe("fork: the workspace the helper reports to the Host", () => {
  /** The params the Host would see for one `resolveHeaders` call. */
  async function sent(
    remembered: { workspacePath: string; workspaceIdentity?: string },
    request: { workspacePath: string; workspaceKey: string },
  ) {
    const seen: Array<Record<string, unknown>> = [];
    const auth = createHelperOfficialAuth({
      env: { ZCODE_ENV: "test", ZCODE_BASE_URL: ORIGIN },
      network: {},
      appVersion: "0.0.0",
      requestClient: ((_method: string, params: Record<string, unknown>) => {
        seen.push(params);
        return Promise.resolve({ ok: false, reason: "official_auth_unavailable" });
      }) as never,
    });
    auth.rememberWorkspace(remembered);
    await auth.officialMcpAuth.authHeadersPort.resolveHeaders({
      mcpKey: "main",
      pluginId: "p@inline",
      targetOrigin: ORIGIN,
      ...request,
    });
    return seen[0]?.workspace as Record<string, unknown>;
  }

  it("keeps the key rule: key is the identity, else the path, in the same params", async () => {
    expect(
      await sent(
        { workspacePath: "/project", workspaceIdentity: " remote:ws-1 " },
        { workspacePath: "/project", workspaceKey: "remote:ws-1" },
      ),
    ).toEqual({ workspacePath: "/project", workspaceIdentity: "remote:ws-1", workspaceKey: "remote:ws-1" });
    expect(
      await sent({ workspacePath: "/project" }, { workspacePath: "/project", workspaceKey: "/project" }),
    ).toEqual({ workspacePath: "/project", workspaceKey: "/project" });
  });

  it("reports the workspace's own path for an execution worktree, so the key rule still holds", async () => {
    // A session running in a worktree connects with the worktree as its working directory but the project's key.
    expect(
      await sent({ workspacePath: "/project" }, { workspacePath: "/project/.wt/a", workspaceKey: "/project" }),
    ).toEqual({ workspacePath: "/project", workspaceKey: "/project" });
  });
});

describe("fork: official-auth stdio server through the helper", () => {
  const plugin = {
    name: "official-stdio",
    script: STDIO_SERVER,
    server: { type: "stdio", command: process.execPath, args: ["${ZCODE_PLUGIN_ROOT}/server.mjs"], auth: AUTH },
  };

  it("stamps the Host's identity on every message, asks per call, and sends the workspace identity", async () => {
    const home = await tempHome({ ...plugin, server: { ...plugin.server, command: process.execPath } });
    let call = 0;
    const { helper, server } = await openedHelper(
      home.env,
      home.workspace,
      {
        [AUTH_METHOD]: () => {
          call += 1;
          return { result: { ok: true, headers: { Authorization: `Bearer ${FAKE_TOKEN}-${call}` } } };
        },
      },
      plugin.name,
    );
    expect((await helper.request("helper/mcp/connect", { connection: "c1", server, workspace: helper.workspace })).error).toBeUndefined();
    const first = await helper.callTool("c1", 1, "whoami");
    const second = await helper.callTool("c1", 2, "whoami");
    const stamped = (reply: typeof first) => JSON.parse(reply.result?.content?.[0]?.text ?? "null") as { ok: boolean; headers: Record<string, string> };
    expect(stamped(first).ok).toBe(true);
    // No cache: the Host's rotation shows up on the next call.
    expect(stamped(first).headers.Authorization).not.toEqual(stamped(second).headers.Authorization);
    expect(helper.reverseRequests.length).toBeGreaterThan(2);
    for (const request of helper.reverseRequests) {
      const params = request.params as Record<string, unknown>;
      expect(request.method).toBe(AUTH_METHOD);
      expect(params).toMatchObject({
        pluginId: `${plugin.name}@inline`,
        mcpKey: "main",
        targetOrigin: ORIGIN,
        workspace: { workspacePath: home.workspace, workspaceIdentity: "remote:ws-1", workspaceKey: "remote:ws-1" },
      });
      // Nothing in the request is a secret.
      expect(JSON.stringify(params)).not.toContain(FAKE_TOKEN);
      expect(params.consumer ?? "mcp-server").toBe("mcp-server");
    }
    helper.close();
    await helper.done;
  }, 60_000);

  it("sends the reason to the plugin when the Host has no identity, and keeps serving", async () => {
    const home = await tempHome(plugin);
    let signedIn = true;
    const { helper, server } = await openedHelper(
      home.env,
      home.workspace,
      {
        [AUTH_METHOD]: () =>
          signedIn
            ? { result: { ok: true, headers: { Authorization: `Bearer ${FAKE_TOKEN}` } } }
            : { result: { ok: false, reason: "official_auth_unavailable" } },
      },
      plugin.name,
    );
    await helper.request("helper/mcp/connect", { connection: "c1", server, workspace: helper.workspace });
    signedIn = false;
    const out = await helper.callTool("c1", 1, "whoami");
    expect(JSON.parse(out.result?.content?.[0]?.text ?? "null")).toEqual({ ok: false, reason: "official_auth_unavailable" });
    signedIn = true;
    const back = await helper.callTool("c1", 2, "whoami");
    expect(JSON.parse(back.result?.content?.[0]?.text ?? "null")).toMatchObject({ ok: true });
    helper.close();
    await helper.done;
  }, 60_000);

  it("refuses to ask the Host when the target origin is not the Host's ZCode origin", async () => {
    // ZCODE_BASE_URL is plain http on a non-loopback host: the trust check fails before any Host request.
    const home = await tempHome(plugin, { ZCODE_BASE_URL: "http://evil.example.test" });
    const { helper, server } = await openedHelper(home.env, home.workspace, {
      [AUTH_METHOD]: () => ({ result: { ok: true, headers: { Authorization: `Bearer ${FAKE_TOKEN}` } } }),
    }, plugin.name);
    await helper.request("helper/mcp/connect", { connection: "c1", server, workspace: helper.workspace });
    const out = await helper.callTool("c1", 1, "whoami");
    expect(JSON.parse(out.result?.content?.[0]?.text ?? "null")).toEqual({ ok: false, reason: "official_mcp_origin_untrusted" });
    expect(helper.reverseRequests).toHaveLength(0);
    helper.close();
    await helper.done;
  }, 60_000);

  it("writes no header value to any log or storage file", async () => {
    const home = await tempHome(plugin);
    const { helper, server } = await openedHelper(home.env, home.workspace, {
      [AUTH_METHOD]: () => ({ result: { ok: true, headers: { Authorization: `Bearer ${FAKE_TOKEN}` } } }),
    }, plugin.name);
    await helper.request("helper/mcp/connect", { connection: "c1", server, workspace: helper.workspace });
    await helper.callTool("c1", 1, "whoami");
    helper.close();
    await helper.done;
    expect(await readdir(home.logDir).catch(() => [])).not.toHaveLength(0);
    expect(await filesContaining(home.logDir, FAKE_TOKEN)).toEqual([]);
    expect(await filesContaining(home.storageDir, FAKE_TOKEN)).toEqual([]);
  }, 60_000);
});

describe("fork: official-auth http server through the helper", () => {
  async function httpHome(headersFor: (call: number) => Record<string, string> | undefined) {
    const upstream = await startHttpServer();
    const home = await tempHome(
      { name: "official-http", server: { type: "http", url: `${upstream.origin}/mcp`, auth: AUTH } },
      { ZCODE_OFFICIAL_MCP_DEV_TRUSTED_ORIGINS: upstream.origin },
    );
    let call = 0;
    const { helper, server } = await openedHelper(home.env, home.workspace, {
      [AUTH_METHOD]: () => {
        call += 1;
        const headers = headersFor(call);
        return { result: headers ? { ok: true, headers } : { ok: false, reason: "official_auth_unavailable" } };
      },
    }, "official-http");
    return { upstream, home, helper, server };
  }

  it("carries identity on discovery and on each call, and re-resolves per request", async () => {
    const { upstream, helper, server } = await httpHome((call) => ({
      Authorization: `Bearer ${FAKE_TOKEN}-${call}`,
      "X-Bigmodel-Authorization": `Bearer ${FAKE_TOKEN}-b${call}`,
    }));
    expect((await helper.request("helper/mcp/connect", { connection: "c1", server, workspace: helper.workspace })).error).toBeUndefined();
    const reply = await helper.callTool("c1", 1, "search");
    expect(reply.result?.content?.[0]?.text).toBe("found");
    expect(upstream.seen.map((entry) => entry.method)).toEqual(expect.arrayContaining(["initialize", "tools/list", "tools/call"]));
    for (const entry of upstream.seen) expect(entry.authorization).toMatch(new RegExp(`^Bearer ${FAKE_TOKEN}-\\d+$`));
    const values = upstream.seen.map((entry) => entry.authorization);
    expect(new Set(values).size).toBe(values.length);
    helper.close();
    await helper.done;
  }, 60_000);

  it("still sends the call, without identity, when the Host has none", async () => {
    const { upstream, helper, server } = await httpHome(() => undefined);
    await helper.request("helper/mcp/connect", { connection: "c1", server, workspace: helper.workspace });
    const reply = await helper.callTool("c1", 1, "search");
    expect(reply.result?.content?.[0]?.text).toBe("found");
    expect(upstream.seen.length).toBeGreaterThan(0);
    for (const entry of upstream.seen) expect(entry.authorization).toBeUndefined();
    helper.close();
    await helper.done;
  }, 60_000);
});

describe("fork: the command endpoint env", () => {
  const plugin = { name: "official-env", script: STDIO_SERVER, server: { type: "stdio", command: process.execPath, args: ["${ZCODE_PLUGIN_ROOT}/server.mjs"], auth: AUTH } };

  it("gives a session its endpoint address and token, stable until released", async () => {
    const home = await tempHome(plugin);
    const helper = startHelper(home.env, home.workspace, {});
    await helper.request("helper/initialize", { protocolVersion: FORK_RUST_HELPER_PROTOCOL_VERSION });
    const ask = async (sessionId: string) =>
      (await helper.request("helper/officialEndpoint/env", { sessionId, workspace: helper.workspace })).result as { env: Record<string, string> };
    const a1 = await ask("s-a");
    const a2 = await ask("s-a");
    const b = await ask("s-b");
    expect(Object.keys(a1.env).sort()).toEqual(["ZCODE_OFFICIAL_ENDPOINT", "ZCODE_OFFICIAL_ENDPOINT_TOKEN"]);
    expect(a2.env).toEqual(a1.env);
    expect(b.env.ZCODE_OFFICIAL_ENDPOINT).toEqual(a1.env.ZCODE_OFFICIAL_ENDPOINT);
    expect(b.env.ZCODE_OFFICIAL_ENDPOINT_TOKEN).not.toEqual(a1.env.ZCODE_OFFICIAL_ENDPOINT_TOKEN);
    helper.notify("helper/officialEndpoint/release", { sessionId: "s-a" });
    await helper.request("helper/ping", {});
    expect((await ask("s-a")).env.ZCODE_OFFICIAL_ENDPOINT_TOKEN).not.toEqual(a1.env.ZCODE_OFFICIAL_ENDPOINT_TOKEN);
    const refused = await helper.request("helper/officialEndpoint/env", { sessionId: "s-c" });
    expect(refused.error?.code).toBe(-32602);
    helper.close();
    await helper.done;
  }, 60_000);
});
