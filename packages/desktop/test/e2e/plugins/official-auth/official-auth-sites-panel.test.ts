// Official-auth plugin: zcode-site Sites panel (stdio MCP server), specs/fork-rust-official-auth-plugins.md AO-23.
// The panel is the real plugin UI in the plugin sandbox. Its data comes from MCP resource reads on the real stdio
// server, which gets the identity from `params._meta["com.zcode/official-mcp-auth"]` and calls the fake zcode-server.
// Under Rust the stdio server runs in the Node helper; under the Node agent it runs in the agent.
import { clearAppData } from "#e2e/helpers/desktop-app";
import { prepareV4ConversationE2E } from "#e2e/helpers/v4-conversation";
import {
  clickPluginControl,
  openPluginSettings,
  waitForPluginControl,
} from "#e2e/helpers/plugin-management-lifecycle";
import {
  FAKE_SITE_ID,
  readFixtureStatus,
  type RecordedRequest,
} from "#e2e/helpers/official-auth-plugins-fixture";

const SITES_PLUGIN_ID = "zcode-site@zcode-plugins-official";
const SITE_NAME = "E2E Fixture Site";

/** Text of every plugin sandbox page (the panel renders in a sandboxed frame inside a webContents). */
async function readSandboxText(): Promise<string> {
  return browser.electron.execute(async (electron) => {
    const texts: string[] = [];
    for (const guest of electron.webContents.getAllWebContents()) {
      if (!guest.getURL().startsWith("zcode-sandbox://")) continue;
      for (const frame of guest.mainFrame.frames) {
        const text = await frame
          .executeJavaScript("document.body ? document.body.innerText : ''")
          .catch(() => "");
        if (typeof text === "string" && text) texts.push(text);
      }
    }
    return texts.join("\n---\n");
  });
}

describe("Official-auth plugin zcode-site Sites panel (AO-23)", () => {
  after(async () => {
    await browser.electron.restoreAllMocks();
    await clearAppData();
  });

  it("opens the Sites panel and lists the site served through the stdio identity", async function () {
    this.timeout(300_000);
    await prepareV4ConversationE2E({ skipProvider: true });
    await openPluginSettings();
    // The official plugin is listed in the public segment; fall back to the personal one for older layouts.
    for (const segment of ["plugin-store-segment-public", "plugin-store-segment-personal"]) {
      await clickPluginControl(segment);
      try {
        await waitForPluginControl("plugin-store-open-ui", { pluginId: SITES_PLUGIN_ID }, 15_000);
        break;
      } catch {
        // try the next segment
      }
    }
    await clickPluginControl("plugin-store-open-ui", { pluginId: SITES_PLUGIN_ID });

    let latest = "";
    await browser.waitUntil(
      async () => {
        latest = await readSandboxText();
        return latest.includes(SITE_NAME);
      },
      {
        timeout: 90_000,
        timeoutMsg: "The Sites panel never listed the fixture site",
        interval: 1_000,
      },
    );

    const status = await readFixtureStatus();
    const listed: RecordedRequest[] = status.requests.filter(
      (entry) => entry.path === "/api/v1/sites",
    );
    expect(listed.length).toBeGreaterThan(0);
    expect(listed.every((entry) => entry.authorization === "Bearer mock-token")).toBe(true);
    expect(listed.at(-1)?.headerNames).toContain("x-zcode-app-version");
    expect(FAKE_SITE_ID).toBeTruthy();
  });
});
