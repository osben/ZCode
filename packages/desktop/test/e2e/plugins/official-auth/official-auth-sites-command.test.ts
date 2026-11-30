// Official-auth plugin: zcode-site command endpoint, specs/fork-rust-official-auth-plugins.md AO-24.
// A Bash child of the session gets ZCODE_OFFICIAL_ENDPOINT and a per-session token. The endpoint (in the Node agent, or
// in the Node helper under Rust) fetches the identity from the Host and forwards the request to the fake zcode-server.
// The probe is a small node script that does what the site-deploy skill's zcode-site.mjs does for `status`.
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
  type RecordedRequest,
} from "#e2e/helpers/official-auth-plugins-fixture";

const MARKER = "E2E_OFFICIAL_AUTH_SITES_COMMAND";
const TURN_TIMEOUT_MS = 120_000;
const credentialsFile = () => getE2EAppDataPaths().credentialsFile;

const siteRequests = (requests: RecordedRequest[]) =>
  requests.filter((entry) => entry.path === "/api/v1/sites");

async function runTurn(name: string, toolCallId: string): Promise<string> {
  const marker = `${MARKER}_${name}`;
  await sendV4Prompt(`${marker}: check the site endpoint, then answer.`);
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

describe("Official-auth plugin zcode-site command endpoint (AO-24)", () => {
  after(async () => {
    await browser.electron.restoreAllMocks();
    await clearAppData();
  });

  it("forwards a session command with the Host identity, refuses a foreign token with 403, and reports 401 when signed out", async function () {
    this.timeout(600_000);
    await prepareV4ConversationE2E();
    await startNewV4Draft();
    await ensureToolCrossProductFullAccessMode();

    const ok = await runTurn("OK", "toolu_e2e_official_auth_site_1");
    expect(ok).toContain("status=200");
    expect(ok).toContain("E2E Fixture Site");
    let status = await readFixtureStatus();
    const forwarded = siteRequests(status.requests).at(-1);
    expect(forwarded?.authorization).toBe("Bearer mock-token");
    // Added by the endpoint, not by the client: proves the request went through it.
    expect(forwarded?.headerNames).toContain("x-zcode-app-version");
    const forwardedCount = siteRequests(status.requests).length;

    const bogus = await runTurn("BOGUS_TOKEN", "toolu_e2e_official_auth_site_2");
    expect(bogus).toContain("status=403");
    expect(bogus).toContain("error=invalid");
    status = await readFixtureStatus();
    // A refused token must not reach the server.
    expect(siteRequests(status.requests).length).toBe(forwardedCount);

    await setFakeLogin(credentialsFile(), null);
    const signedOut = await runTurn("SIGNED_OUT", "toolu_e2e_official_auth_site_3");
    expect(signedOut).toContain("status=401");
    expect(signedOut).toContain("error=unauthenticated");
    status = await readFixtureStatus();
    expect(siteRequests(status.requests).length).toBe(forwardedCount);
  });
});
