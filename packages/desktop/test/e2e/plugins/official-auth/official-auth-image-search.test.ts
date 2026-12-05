// Official-auth plugin: image-search (http MCP server), specs/fork-rust-official-auth-plugins.md AO-20, AO-21, AO-22, AO-26.
// The real image-search plugin comes from the seeded official plugin cache. A fake zcode-server (the ZCODE_BASE_URL
// origin, see helpers/official-auth-plugins-fixture.ts) records which MCP requests carried identity headers.
// The same spec runs under the Rust agent (Node helper hosts the server) and the Node agent.
import { clearAppData, getE2EAppDataPaths } from "#e2e/helpers/desktop-app";
import {
  prepareV4ConversationE2E,
  sendV4Prompt,
  startNewV4Draft,
  waitForV4AssistantMessageContaining,
  waitForV4ConversationState,
  waitForV4UserMessageContaining,
} from "#e2e/helpers/v4-conversation";
import { ensureToolCrossProductFullAccessMode } from "#e2e/helpers/conversation-session-tool-cross-product";
import { getLatestUpstreamToolResultByToolCallId } from "#e2e/helpers/conversation-session-network";
import {
  readFixtureStatus,
  setFakeLogin,
  setImageSearchMode,
  type RecordedRequest,
} from "#e2e/helpers/official-auth-plugins-fixture";

const MARKER = "E2E_OFFICIAL_AUTH_IMAGE_SEARCH";
const TURN_TIMEOUT_MS = 120_000;

const credentialsFile = () => getE2EAppDataPaths().credentialsFile;

const calls = (requests: RecordedRequest[], method: string) =>
  requests.filter((entry) => entry.path.endsWith("/image_search") && entry.method === method);

async function runTurn(name: string, toolCallId: string): Promise<string> {
  const marker = `${MARKER}_${name}`;
  await sendV4Prompt(`${marker}: search images for cats, then answer.`);
  await waitForV4UserMessageContaining(marker);
  await waitForV4AssistantMessageContaining(`${marker}_DONE`, TURN_TIMEOUT_MS);
  await waitForV4ConversationState(
    (snapshot) => snapshot.state === "idle" && snapshot.queueCount === 0,
    `${name}: conversation did not return to idle`,
    TURN_TIMEOUT_MS,
  );
  const result = await getLatestUpstreamToolResultByToolCallId(toolCallId);
  if (!result) throw new Error(`${name}: the model never received the tool result`);
  return result.content;
}

describe("Official-auth plugin image-search (AO-20 to AO-22, AO-26)", () => {
  after(async () => {
    await setImageSearchMode("ok").catch(() => undefined);
    await browser.electron.restoreAllMocks();
    await clearAppData();
  });

  it("sends identity while signed in, none while signed out, picks the new login up without reconnect, and ends a 401 after one retry", async function () {
    this.timeout(600_000);
    await prepareV4ConversationE2E();
    await startNewV4Draft();
    await ensureToolCrossProductFullAccessMode();

    // AO-20: signed in.
    const signedIn = await runTurn("SIGNED_IN", "toolu_e2e_official_auth_image_1");
    expect(signedIn).toContain("e2e-image-result");
    let status = await readFixtureStatus();
    const firstCall = calls(status.requests, "tools/call").at(-1);
    expect(firstCall?.authorization).toBe("Bearer mock-token");
    expect(firstCall?.headerNames).toContain("authorization");
    // Every initialize of this connection carried identity.
    expect(calls(status.requests, "initialize").every((entry) => entry.authorization)).toBe(true);
    const initializesAfterSignedIn = calls(status.requests, "initialize").length;
    expect(initializesAfterSignedIn).toBeGreaterThan(0);

    // AO-21: signed out. The call still goes out, without identity; the server's structured error reaches the model.
    await setFakeLogin(credentialsFile(), null);
    const signedOut = await runTurn("SIGNED_OUT", "toolu_e2e_official_auth_image_2");
    status = await readFixtureStatus();
    const anonymousCall = calls(status.requests, "tools/call").at(-1);
    expect(anonymousCall?.authorization).toBeNull();
    expect(anonymousCall?.headerNames).toEqual([]);
    expect(signedOut).toMatch(/not authenticated|official_auth_unavailable/u);
    expect(signedOut).not.toContain("e2e-image-result");

    // AO-22: signed in again with a different fake token; no new connection is made.
    await setFakeLogin(credentialsFile(), "mock-token-relogin");
    const relogin = await runTurn("RELOGIN", "toolu_e2e_official_auth_image_3");
    expect(relogin).toContain("e2e-image-result");
    status = await readFixtureStatus();
    expect(calls(status.requests, "tools/call").at(-1)?.authorization).toBe(
      "Bearer mock-token-relogin",
    );
    expect(calls(status.requests, "initialize").length).toBe(initializesAfterSignedIn);

    // AO-26: the server rejects the token (expired). One retry, then official_auth_rejected.
    const callsBeforeExpiry = calls(status.requests, "tools/call").length;
    await setImageSearchMode("expired");
    const expired = await runTurn("EXPIRED", "toolu_e2e_official_auth_image_4");
    status = await readFixtureStatus();
    const expiredCalls = calls(status.requests, "tools/call").slice(callsBeforeExpiry);
    expect(expiredCalls.map((entry) => entry.responseStatus)).toEqual([401, 401]);
    // The retry reuses the connection: no initialize between or after the two attempts.
    expect(calls(status.requests, "initialize").length).toBe(initializesAfterSignedIn);
    // The agent maps the failure kind official_auth_rejected to this text. Rust adds an "MCP error -32603:" prefix
    // that the Node agent does not, so only the common part is pinned.
    expect(expired).toContain("official MCP rejected the current credential");
  });
});
