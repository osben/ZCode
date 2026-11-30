// Fork: official-auth plugins under the Rust agent (specs/fork-rust-official-auth-plugins.md).
//
// The helper hosts the official-auth MCP servers and the command endpoint, as Node's agent does. It never holds a
// credential: every request asks Rust (`interaction/requestOfficialMcpAuthHeaders`), which checks the workspace and
// asks the Host. Headers live in memory for one request. Nothing here logs a header value.
import { createMcpTransportFetch } from "@zcode/adapters";
import {
  createOfficialMcpTrustedOriginRegistry,
  OFFICIAL_MCP_DEV_TRUSTED_ORIGINS_ENV,
  resolveRuntimeZCodeEndpointOrigin,
  zcodeProtocolMethods,
} from "@zcode/shared";
import type { Logger } from "@zcode/contracts";
import {
  createOfficialCommandAuthHeadersPort,
  createOfficialMcpAuthHeadersPort,
  type OfficialMcpAuthRequestContext,
} from "../zcode-protocol/official-mcp-auth-port.js";
import {
  createOfficialCommandEndpoint,
  type OfficialCommandEndpoint,
} from "../official-command-endpoint/index.js";
import { type HelperWorkspace, workspaceKeyOf } from "./f3-protocol.js";
import type { ForkRustHelperClient } from "./rust-client.js";

/** The only Host methods the helper may ask for, through Rust. The browser pair is relayed by the browser control. */
export const HELPER_HOST_METHODS: ReadonlySet<string> = new Set([
  zcodeProtocolMethods.interactionBrowserList,
  zcodeProtocolMethods.interactionBrowserExecute,
  zcodeProtocolMethods.interactionRequestOfficialMcpAuthHeaders,
]);

/** The helper's Host client: every method outside [`HELPER_HOST_METHODS`] is refused before it leaves the process. */
export function createHelperRequestClient(
  client: Pick<ForkRustHelperClient, "request">,
): OfficialMcpAuthRequestContext["requestClient"] {
  return <T>(
    method: string,
    params: unknown,
    resultSchema: { parse(input: unknown): T },
    options?: { signal?: AbortSignal },
  ) => {
    if (!HELPER_HOST_METHODS.has(method))
      return Promise.reject(new Error("The Rust agent's Node helper has no Host client"));
    return client
      .request<unknown>(method, params as Record<string, unknown>, options?.signal)
      .then((result) => resultSchema.parse(result));
  };
}

export interface HelperOfficialAuthDeps {
  env: NodeJS.ProcessEnv;
  network: Parameters<typeof createMcpTransportFetch>[0]["network"];
  appVersion: string;
  requestClient: OfficialMcpAuthRequestContext["requestClient"];
  logger?: Logger;
}

export interface HelperOfficialAuth {
  /** The `officialMcpAuth` option of the helper's MCP pool. */
  officialMcpAuth: {
    authHeadersPort: ReturnType<typeof createOfficialMcpAuthHeadersPort>;
    resolveZCodeApiOrigin: () => string;
    trustedOrigins: ReturnType<typeof createOfficialMcpTrustedOriginRegistry>;
  };
  /** Remembers a workspace's identity under its key; the pool reports only the key and the working directory. */
  rememberWorkspace(workspace: HelperWorkspace): void;
  endpoint: OfficialCommandEndpoint;
  /** Forgets one session's endpoint token. */
  releaseSession(sessionId: string): void;
}

/**
 * Same inputs as the Node agent: the target origin comes from the env the Host gave this process at spawn
 * (`ZCODE_BASE_URL` carries the Host's resolved origin, `buildAgentEndpointOriginEnv`), through the same function the
 * Host's own second check uses.
 */
export function createHelperOfficialAuth(deps: HelperOfficialAuthDeps): HelperOfficialAuth {
  const workspaces = new Map<string, { workspacePath: string; workspaceIdentity?: string }>();
  const context: OfficialMcpAuthRequestContext = { requestClient: deps.requestClient };
  const resolveZCodeApiOrigin = (): string => resolveRuntimeZCodeEndpointOrigin(deps.env);
  const authHeadersPort = createOfficialMcpAuthHeadersPort({
    resolveContext: () => context,
    // The key and the identity are the ones Rust sent at connect, never guessed from a path. The path reported is the
    // workspace's own, not an execution worktree's: the Rust relay requires `workspaceKey` to equal
    // `workspaceIdentity?.trim() || workspacePath` of the same params (Node's key rule), and a worktree session keeps
    // its project's key.
    resolveWorkspace: ({ workspaceIdentity: identity, workspacePath, workspaceKey }) => {
      const known = workspaceKey ? workspaces.get(workspaceKey) : undefined;
      const path = known?.workspacePath ?? workspacePath;
      if (!path) return undefined;
      const resolvedIdentity = identity?.trim() || known?.workspaceIdentity;
      return {
        ...(resolvedIdentity ? { workspaceIdentity: resolvedIdentity } : {}),
        workspaceKey: workspaceKey || resolvedIdentity || path,
        workspacePath: path,
      };
    },
  });
  const endpoint = createOfficialCommandEndpoint({
    resolveHeaders: createOfficialCommandAuthHeadersPort({
      resolveContext: () => context,
      ...(deps.logger ? { logger: deps.logger } : {}),
    }).resolveHeaders,
    resolveZCodeApiOrigin,
    appVersion: deps.env.ZCODE_APP_VERSION?.trim() || deps.appVersion,
    fetch: createMcpTransportFetch({ env: deps.env, network: deps.network }),
    ...(deps.logger ? { logger: deps.logger } : {}),
  });
  return {
    officialMcpAuth: {
      authHeadersPort,
      resolveZCodeApiOrigin,
      trustedOrigins: createOfficialMcpTrustedOriginRegistry({
        devTrustedOriginsRaw: deps.env[OFFICIAL_MCP_DEV_TRUSTED_ORIGINS_ENV],
        resolveZCodeApiOrigin,
      }),
    },
    rememberWorkspace(workspace) {
      const identity = workspace.workspaceIdentity?.trim();
      workspaces.set(workspaceKeyOf(workspace), {
        workspacePath: workspace.workspacePath,
        ...(identity ? { workspaceIdentity: identity } : {}),
      });
    },
    endpoint,
    releaseSession: (sessionId) => endpoint.release(sessionId),
  };
}
