import type { AppSettings } from "@zcode/shared";

import type {
  WebRemoteControlDeviceStorage,
  WebRemoteControlRegisteredDevice,
} from "#src/main/web-remote-relay/contract.js";

/**
 * Fork device-key mode: credential entry for the registered device record. The shared setting.json
 * key belongs to the upstream app's zai-jwt relay (specs/relay-v2-migration.md section 15.4).
 */
export const WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL =
  "fork_web-remote-control:relay-v2-device";

/** Credential-shaped store for the device-key device record. */
export interface WebRemoteControlDeviceRecordStore {
  load(key: string): Promise<string | null | undefined>;
  save(key: string, value: string): Promise<void>;
}

const LEGACY_PASS_HASH_CREDENTIAL = "web-remote-control:external-relay:pass_hash";

/**
 * Deletes the pre-V2 pass-hash credential. True only when a value was stored: the credential service
 * answers null for a missing entry, and counting that as present showed the re-pair notice on every start.
 */
export async function deleteWebRemoteControlLegacyCredential(credentials: {
  load(key: string): Promise<string | null | undefined>;
  delete(key: string): Promise<unknown>;
}): Promise<boolean> {
  const hadCredential = (await credentials.load(LEGACY_PASS_HASH_CREDENTIAL)) != null;
  await credentials.delete(LEGACY_PASS_HASH_CREDENTIAL);
  return hadCredential;
}

function parseDeviceRecord(
  raw: string | null | undefined,
): WebRemoteControlRegisteredDevice | undefined {
  if (!raw) return undefined;
  try {
    const value = JSON.parse(raw) as Partial<
      Record<keyof WebRemoteControlRegisteredDevice, unknown>
    >;
    return typeof value.deviceSid === "string" &&
      typeof value.userId === "string" &&
      typeof value.endpointOrigin === "string"
      ? { deviceSid: value.deviceSid, userId: value.userId, endpointOrigin: value.endpointOrigin }
      : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Persists the V2 device identity and discards pre-V2 pairing data.
 * clearLegacy() resolves to true when pre-V2 pairing material was present and removed, so the
 * manager can tell the user that every phone must pair again (no silent failure).
 */
export function createWebRemoteControlDeviceStorage(dependencies: {
  loadSettings(): Promise<AppSettings>;
  patchSettings(patch: Partial<AppSettings>): Promise<void>;
  /** Returns true when a legacy pass-hash credential existed and was deleted. */
  deleteLegacyCredential(): Promise<boolean>;
  /** Device-key mode: keep the device record here instead of the shared setting.json key. */
  deviceRecordStore?: WebRemoteControlDeviceRecordStore;
}): WebRemoteControlDeviceStorage {
  const recordStore = dependencies.deviceRecordStore;
  // Concurrent callers share one in-flight cleanup; a settled cleanup is not cached, so each call
  // reports only what it actually removed (a repeat call finds nothing and resolves to false).
  let inFlight: Promise<boolean> | undefined;
  return {
    load: async () =>
      recordStore
        ? parseDeviceRecord(
            await recordStore.load(WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL),
          )
        : (await dependencies.loadSettings()).webRemoteControlRelayV2Device,
    save: (device) =>
      recordStore
        ? recordStore.save(
            WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL,
            JSON.stringify({
              deviceSid: device.deviceSid,
              userId: device.userId,
              endpointOrigin: device.endpointOrigin,
            }),
          )
        : dependencies.patchSettings({ webRemoteControlRelayV2Device: device }),
    clearLegacy: () => {
      inFlight ??= (async () => {
        const settings = await dependencies.loadSettings();
        const hadLegacyDevice = settings?.webRemoteControlExternalRelayDevice !== undefined;
        const hadLegacyCredential = await dependencies.deleteLegacyCredential();
        // Idempotent: always clear the legacy settings field so a retry after a failed write converges.
        await dependencies.patchSettings({ webRemoteControlExternalRelayDevice: undefined });
        return hadLegacyDevice || hadLegacyCredential;
      })().finally(() => {
        inFlight = undefined;
      });
      return inFlight;
    },
  };
}
