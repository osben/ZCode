import type { AppSettings } from "@zcode/shared";
import { describe, expect, it, vi } from "vitest";
import {
  createWebRemoteControlDeviceStorage,
  createWebRemoteControlV2Http,
  deleteOfflineWebRemoteControlDevices,
  deleteWebRemoteControlLegacyCredential,
  webRemoteControlRelayFailureDetail,
  WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL,
} from "#src/main/web-remote-relay/index.js";

// The upstream app writes this record for its own zai-jwt relay into the shared setting.json.
const upstreamRecord = {
  deviceSid: "upstream-sid",
  userId: "00000000-0000-4000-8000-000000000000",
  endpointOrigin: "https://zcode.example",
};
const forkRecord = {
  deviceSid: "fork-sid",
  userId: "dk:fixture",
  endpointOrigin: "https://web.example",
};

function storageFixture(withRecordStore: boolean) {
  let settings = { webRemoteControlRelayV2Device: upstreamRecord } as unknown as AppSettings;
  const credentials = new Map<string, string>();
  const patchSettings = vi.fn(async (patch: Partial<AppSettings>) => {
    settings = { ...settings, ...patch };
  });
  const storage = createWebRemoteControlDeviceStorage({
    loadSettings: async () => settings,
    patchSettings,
    deleteLegacyCredential: async () => false,
    ...(withRecordStore
      ? {
          deviceRecordStore: {
            load: async (key: string) => credentials.get(key) ?? null,
            save: async (key: string, value: string) => void credentials.set(key, value),
          },
        }
      : {}),
  });
  return { storage, credentials, patchSettings, settings: () => settings };
}

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "Content-Type": "application/json" },
  });
}

const relayDevice = (sid: string, mid: string, online: boolean) => ({
  device_sid: sid,
  device_mid: mid,
  online,
  created_at: 1_796_000_000,
  meta: {},
});

describe("device-key device record", () => {
  it("ignores the upstream setting.json record and keeps its own in the fork_ credential", async () => {
    const fixture = storageFixture(true);
    expect(await fixture.storage.load()).toBeUndefined();

    await fixture.storage.save(forkRecord);

    expect(await fixture.storage.load()).toEqual(forkRecord);
    expect(
      JSON.parse(fixture.credentials.get(WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL)!),
    ).toEqual(forkRecord);
    expect(fixture.patchSettings).not.toHaveBeenCalled();
    expect(fixture.settings().webRemoteControlRelayV2Device).toEqual(upstreamRecord);
  });

  it("treats an unreadable fork record as missing", async () => {
    const fixture = storageFixture(true);
    fixture.credentials.set(WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL, "{not json");
    expect(await fixture.storage.load()).toBeUndefined();
  });

  it("keeps the upstream setting.json record in zai-jwt mode", async () => {
    const fixture = storageFixture(false);
    expect(await fixture.storage.load()).toEqual(upstreamRecord);
    await fixture.storage.save(forkRecord);
    expect(fixture.patchSettings).toHaveBeenCalledWith({
      webRemoteControlRelayV2Device: forkRecord,
    });
  });
});

describe("legacy pass-hash credential", () => {
  it("reports re-pair only when a value was stored", async () => {
    const credentials = {
      load: vi.fn(async () => null),
      delete: vi.fn(async () => undefined),
    };
    expect(await deleteWebRemoteControlLegacyCredential(credentials)).toBe(false);
    credentials.load.mockResolvedValueOnce("hash" as never);
    expect(await deleteWebRemoteControlLegacyCredential(credentials)).toBe(true);
    expect(credentials.delete).toHaveBeenCalledTimes(2);
  });
});

describe("orphan device cleanup", () => {
  it("deletes only offline devices with the same device_mid", async () => {
    const calls: string[] = [];
    const fetcher = vi.fn(async (url: URL | RequestInfo, init?: RequestInit) => {
      const path = new URL(String(url)).pathname;
      calls.push(`${init?.method} ${path} ${init?.body ?? ""}`.trim());
      if (path === "/api/v1/remote/device" && init?.method === "GET") {
        return jsonResponse({
          code: 0,
          msg: "ok",
          data: [
            relayDevice("old-1", "mid-a", false),
            relayDevice("live", "mid-a", true),
            relayDevice("other", "mid-b", false),
            relayDevice("old-2", "mid-a", false),
          ],
        });
      }
      return jsonResponse({ code: 0, msg: "ok" });
    });
    const http = createWebRemoteControlV2Http("https://relay.example", fetcher as typeof fetch);

    const deleted = await deleteOfflineWebRemoteControlDevices(http, {
      deviceMid: "mid-a",
      jwt: "relay-jwt",
      signal: new AbortController().signal,
    });

    expect(deleted).toBe(2);
    expect(calls).toEqual([
      "GET /api/v1/remote/device",
      'POST /api/v1/remote/device/delete {"device_sid":"old-1"}',
      'POST /api/v1/remote/device/delete {"device_sid":"old-2"}',
    ]);
  });
});

describe("relay failure detail", () => {
  it("names the call, status and relay code without the body", async () => {
    const fetcher = vi.fn(
      async () =>
        new Response(JSON.stringify({ code: 4029, msg: "too many devices" }), { status: 429 }),
    );
    const http = createWebRemoteControlV2Http("https://relay.example", fetcher as typeof fetch);
    const error = await http
      .register("mid-a", "relay-jwt", new AbortController().signal)
      .catch((caught: unknown) => caught);
    expect((error as Error).message).toBe("relay-unavailable");
    expect((error as { retryable: boolean }).retryable).toBe(false);
    expect(webRemoteControlRelayFailureDetail(error)).toBe("register status=429 code=4029");
  });
});
