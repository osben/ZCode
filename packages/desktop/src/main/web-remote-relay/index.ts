export type * from "#src/main/web-remote-relay/contract.js";
export {
  createWebRemoteControlDeviceStorage,
  deleteWebRemoteControlLegacyCredential,
  WEB_REMOTE_CONTROL_DEVICE_KEY_DEVICE_RECORD_CREDENTIAL,
  type WebRemoteControlDeviceRecordStore,
} from "#src/main/web-remote-relay/webRemoteControlDeviceStorage.js";
export {
  buildWebRemoteControlClientLanguageHeader,
  createWebRemoteControlV2Http,
  deleteOfflineWebRemoteControlDevices,
  webRemoteControlRelayFailureDetail,
} from "#src/main/web-remote-relay/webRemoteControlV2Http.js";
export {
  respondToWebRemoteControlActionRequest,
  type RunWebRemoteControlRendererAction,
  type WebRemoteControlActionRequestPayload,
} from "#src/main/web-remote-relay/webRemoteControlActionRequests.js";
export { runWebRemoteControlActionInRenderer } from "#src/main/web-remote-relay/webRemoteControlRendererAction.js";
export { WebRemoteControlDeviceTransport } from "#src/main/web-remote-relay/webRemoteControlTransport.js";
export {
  createWebRemoteControlRelayBearer,
  type WebRemoteControlRelayBearer,
} from "#src/main/web-remote-relay/webRemoteControlRelaySession.js";
export {
  createWebRemoteControlDeviceKeyBearer,
  createWebRemoteControlDeviceKeyIdentity,
  WEB_REMOTE_CONTROL_DEVICE_KEY_CREDENTIAL,
  WEB_REMOTE_CONTROL_DEVICE_KEY_PLACEHOLDER_JWT,
  WEB_REMOTE_CONTROL_ENROLLMENT_SECRET_CREDENTIAL,
  resolveWebRemoteControlRelayIdentityMode,
  type WebRemoteControlRelayIdentityMode,
  type WebRemoteControlDeviceKeyBearer,
  type WebRemoteControlDeviceKeyIdentity,
} from "#src/main/web-remote-relay/webRemoteControlDeviceKey.js";
// Mobile log channel: real-time disk persistence, pull orchestration, and export.
export {
  createMobileLogSink,
  MOBILE_LOG_SINK_DEFAULTS,
  sanitizeMobileLogPathSegment,
  serializeMobileLogEntry,
  type MobileLogSink,
  type MobileLogSinkTarget,
} from "#src/main/web-remote-relay/mobileLogSink.js";
export {
  createMobileLogPullCoordinator,
  decodeCompressedMobileLogShard,
  MobileLogPullError,
  type MobileLogPullErrorCode,
  type MobileLogPullQuery,
  type MobileLogPullShard,
  type MobileLogPullSummary,
} from "#src/main/web-remote-relay/mobileLogPull.js";
export {
  MOBILE_LOG_PULL_DEFAULT_WINDOW_MS,
  pullAndExportMobileLogs,
  type MobileLogPullExportDependencies,
} from "#src/main/web-remote-relay/mobileLogPullExport.js";

export {
  MobilePushConnection,
  type MobilePushConnectionContext,
} from "#src/main/web-remote-relay/mobilePushConnection.js";
