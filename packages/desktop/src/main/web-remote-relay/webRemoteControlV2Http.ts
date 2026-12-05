import {
  WEB_REMOTE_CONTROL_RELAY_V2_HTTP,
  type MobilePushEvent,
  parseWebRemoteControlRelayV2HttpResponse,
  WebRemoteControlV2ConnectionError,
  type WebRemoteControlRelayV2HttpOperation,
  type WebRemoteControlRelayV2HttpRequest,
  type WebRemoteControlRelayV2HttpResponse,
} from "@zcode/shared/web-remote-relay";

/**
 * Relay failure that also names the call, for the desktop log only: operation, HTTP status and numeric
 * relay code. Never a body or a token. The message stays the bare reason, as the UI expects.
 */
export function webRemoteControlRelayFailure(
  reason: "auth-required" | "relay-unavailable",
  detail: { operation: string; status?: number; code?: unknown },
  retryable = false,
): WebRemoteControlV2ConnectionError {
  const code = typeof detail.code === "number" ? ` code=${detail.code}` : "";
  const status = detail.status === undefined ? "" : ` status=${detail.status}`;
  return Object.assign(new WebRemoteControlV2ConnectionError(reason, retryable), {
    detail: `${detail.operation}${status}${code}`,
  });
}

/** The call detail attached by webRemoteControlRelayFailure, if any. */
export function webRemoteControlRelayFailureDetail(error: unknown): string | undefined {
  const detail = (error as { detail?: unknown } | null)?.detail;
  return typeof detail === "string" ? detail : undefined;
}

/**
 * Main uses Node fetch directly and not the services HTTP client, which triggers a global logout.
 * This also means it does not get NodeApiClient's source headers: the caller passes the current UI language as X-Client-Language,
 * since without this header the server could only guess the language.
 */
export function createWebRemoteControlV2Http(
  endpointOrigin: string,
  fetcher = fetch,
  getClientLanguage?: () => string | undefined,
) {
  async function request<K extends WebRemoteControlRelayV2HttpOperation>(
    operation: K,
    body: WebRemoteControlRelayV2HttpRequest<K>,
    jwt: string,
    signal: AbortSignal,
  ): Promise<WebRemoteControlRelayV2HttpResponse<K>> {
    const { method, path } = WEB_REMOTE_CONTROL_RELAY_V2_HTTP[operation];
    try {
      const response = await fetcher(new URL(path, endpointOrigin), {
        method,
        headers: {
          Authorization: `Bearer ${jwt}`,
          "Content-Type": "application/json",
          ...buildWebRemoteControlClientLanguageHeader(getClientLanguage),
        },
        body: method === "GET" ? undefined : JSON.stringify(body),
        signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
        redirect: "error",
      });
      if (response.status === 401)
        throw webRemoteControlRelayFailure("auth-required", { operation, status: 401 });
      if (!response.ok) {
        const code = (
          (await response.json().catch(() => undefined)) as { code?: unknown } | undefined
        )?.code;
        throw webRemoteControlRelayFailure(
          "relay-unavailable",
          { operation, status: response.status, code },
          response.status >= 500,
        );
      }
      // Reading the body can also lose the network or time out; hand it to the outer network retry. Only a complete but invalid JSON body is terminal.
      const responseBody = await response.text();
      let value: unknown;
      try {
        value = JSON.parse(responseBody);
      } catch {
        throw new WebRemoteControlV2ConnectionError("relay-unavailable");
      }
      const parsed = parseWebRemoteControlRelayV2HttpResponse(operation, value);
      if (!parsed || parsed.code !== 0)
        throw webRemoteControlRelayFailure("relay-unavailable", {
          operation,
          status: response.status,
          code: parsed?.code,
        });
      return parsed;
    } catch (error) {
      if (error instanceof WebRemoteControlV2ConnectionError) throw error;
      throw new WebRemoteControlV2ConnectionError("relay-unavailable", true);
    }
  }
  return {
    async reportNotification(
      deviceSid: string,
      event: MobilePushEvent,
      jwt: string,
      signal: AbortSignal,
    ): Promise<"accepted" | "ignored" | "rejected"> {
      try {
        const response = await fetcher(
          new URL("/api/v1/remote/notification/events", endpointOrigin),
          {
            method: "POST",
            headers: {
              Authorization: `Bearer ${jwt}`,
              "Content-Type": "application/json",
              ...buildWebRemoteControlClientLanguageHeader(getClientLanguage),
            },
            body: JSON.stringify({ device_sid: deviceSid, event }),
            signal: AbortSignal.any([signal, AbortSignal.timeout(20_000)]),
            redirect: "error",
          },
        );
        if (!response.ok) throw new Error("http_failed");
        const value = (await response.json()) as {
          code?: number;
          data?: { event_id?: string; status?: unknown };
        };
        const status = value?.data?.status;
        if (
          value?.code !== 0 ||
          value.data?.event_id !== event.event_id ||
          (status !== "accepted" && status !== "ignored" && status !== "rejected")
        )
          throw new Error("invalid_receipt");
        return status;
      } catch {
        // Do not expose response bodies or credentials; notification request failures do not enter remote-control auto-retry.
        throw new WebRemoteControlV2ConnectionError("relay-unavailable");
      }
    },
    async register(deviceMid: string, jwt: string, signal: AbortSignal) {
      const result = await request("register", { device_mid: deviceMid }, jwt, signal);
      if (!result.data) throw new WebRemoteControlV2ConnectionError("relay-unavailable");
      return result.data.device_sid;
    },
    async token(jwt: string, signal: AbortSignal) {
      const result = await request("token", { role: "device" }, jwt, signal);
      if (!result.data) throw new WebRemoteControlV2ConnectionError("relay-unavailable");
      return result.data.token;
    },
    async list(jwt: string, signal: AbortSignal) {
      const result = await request("list", {}, jwt, signal);
      if (!result.data) throw new WebRemoteControlV2ConnectionError("relay-unavailable");
      return result.data;
    },
    async delete(deviceSid: string, jwt: string, signal: AbortSignal) {
      await request("delete", { device_sid: deviceSid }, jwt, signal);
    },
  };
}

/**
 * Fork device-key mode: deletes this relay user's offline devices registered with `deviceMid`. Each
 * install is its own relay user, so they are orphans of earlier starts that would otherwise fill the
 * per-user device cap (specs/relay-v2-migration.md section 15.4). Returns how many were deleted.
 */
export async function deleteOfflineWebRemoteControlDevices(
  http: Pick<ReturnType<typeof createWebRemoteControlV2Http>, "list" | "delete">,
  input: { deviceMid: string; jwt: string; signal: AbortSignal },
): Promise<number> {
  const devices = await http.list(input.jwt, input.signal);
  let deleted = 0;
  for (const device of devices) {
    if (device.device_mid !== input.deviceMid || device.online) continue;
    await http.delete(device.device_sid, input.jwt, input.signal);
    deleted += 1;
  }
  return deleted;
}

/** Send X-Client-Language only when the UI language is known; otherwise do not guess the system language, to avoid mismatching the UI. */
export function buildWebRemoteControlClientLanguageHeader(
  getClientLanguage: (() => string | undefined) | undefined,
): Record<string, string> {
  const clientLanguage = getClientLanguage?.()?.trim();
  return clientLanguage ? { "X-Client-Language": clientLanguage } : {};
}
