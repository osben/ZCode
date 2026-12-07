import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { join } from "node:path";
import {
  TID_MODEL_PROVIDER_DISCOVERY_ADD_BUTTON,
  TID_MODEL_PROVIDER_DISCOVERY_CHOOSE_BUTTON,
  TID_MODEL_PROVIDER_DISCOVERY_DIALOG,
  TID_MODEL_PROVIDER_DISCOVERY_OFFER,
  TID_MODEL_PROVIDER_DISCOVERY_ROW,
  TID_MODEL_PROVIDER_NAV_ITEM,
  TID_SETTINGS_PAGE,
  TID_SETTINGS_SECTION_NAV,
  TID_TASK_SETTINGS_BUTTON,
  testId,
} from "@zcode/shared/test-ids";
import { clearAppData, clickTestIdByDom, getE2EAppDataPaths } from "../helpers/desktop-app.js";
import { reloadElectronSessionSafely } from "../helpers/e2e-electron-reload.js";
import { skipOccupationOnboardingIfPresent } from "../helpers/occupation-onboarding.js";

// Contract: specs/fork-provider-model-discovery.md. A mock OpenAI-compatible server on a random
// loopback port answers GET /v1/models; the seeded custom provider has no models, so the card
// probes it on its own and offers the list.

const SETTINGS_FILE = join(getE2EAppDataPaths().appDataDir, "setting.json");
const PROVIDER_ID = "e2e-discovery";
const API_KEY = "e2e-discovery-key";
const navSelector = (key: string) => `[data-testid="${testId(TID_MODEL_PROVIDER_NAV_ITEM, key)}"]`;
const rowSelector = (id: string) =>
  `[data-testid="${testId(TID_MODEL_PROVIDER_DISCOVERY_ROW, id)}"]`;

interface ProviderConfigFile {
  schemaVersion?: number;
  config?: {
    providerConfigRules?: {
      providerRules?: { providerId?: string; config?: { personalModelIds?: string[] } }[];
    };
  } & Record<string, unknown>;
}

function startMockServer(): Promise<{ server: Server; authHeaders: string[] }> {
  const authHeaders: string[] = [];
  const server = createServer((request, response) => {
    if (request.url === "/v1/models" && request.method === "GET") {
      authHeaders.push(String(request.headers.authorization ?? ""));
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          object: "list",
          data: [
            { id: "e2e-coder", object: "model", context_length: 65536 },
            { id: "e2e-small", object: "model" },
          ],
        }),
      );
      return;
    }
    response.writeHead(404).end();
  });
  return new Promise((resolve) =>
    server.listen(0, "127.0.0.1", () => resolve({ server, authHeaders })),
  );
}

async function readConfigFile(): Promise<ProviderConfigFile> {
  const configFile = getE2EAppDataPaths().configFile;
  return existsSync(configFile)
    ? (JSON.parse(await readFile(configFile, "utf8")) as ProviderConfigFile)
    : {};
}

async function readProviderModels(): Promise<string[] | undefined> {
  const file = await readConfigFile();
  return file.config?.providerConfigRules?.providerRules?.find(
    (provider) => provider.providerId === PROVIDER_ID,
  )?.config?.personalModelIds;
}

async function seedProvider(baseUrl: string): Promise<void> {
  const file = await readConfigFile();
  const config = file.config ?? {};
  const rules: unknown[] = (config.providerConfigRules?.providerRules ?? []).filter(
    (rule) => rule.providerId !== PROVIDER_ID,
  );
  rules.push({
    providerId: PROVIDER_ID,
    providerName: "E2E discovery",
    config: {
      group: "standard-personal",
      access: { type: "api-key", apiKey: API_KEY },
      api: { type: "openai-chat-completions", baseUrl },
      personalModelIds: [],
      modelOrder: [],
    },
  });
  await writeFile(
    getE2EAppDataPaths().configFile,
    JSON.stringify({
      schemaVersion: file.schemaVersion ?? 1,
      config: {
        ...config,
        providerConfigRules: { ...config.providerConfigRules, providerRules: rules },
      },
    }),
  );
}

async function visibleNav(key: string, timeout = 20000) {
  await browser.waitUntil(
    async () => {
      for (const element of await $$(navSelector(key))) {
        if (await element.isDisplayed()) return true;
      }
      return false;
    },
    { timeout, timeoutMsg: `nav item not visible: ${key}` },
  );
  for (const element of await $$(navSelector(key))) {
    if (await element.isDisplayed()) return element;
  }
  throw new Error(`nav item disappeared: ${key}`);
}

describe("Provider model discovery", () => {
  let server: Server;
  let authHeaders: string[];

  before(async function () {
    this.timeout(180000);
    ({ server, authHeaders } = await startMockServer());
    const baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}/v1`;
    await skipOccupationOnboardingIfPresent();
    await reloadElectronSessionSafely(browser, {
      afterElectronProcessExit: async () => {
        const settings = existsSync(SETTINGS_FILE)
          ? JSON.parse(await readFile(SETTINGS_FILE, "utf8"))
          : {};
        await writeFile(
          SETTINGS_FILE,
          JSON.stringify({ ...settings, locale: "en-US", localePreference: "en-US" }),
        );
        await seedProvider(baseUrl);
      },
    });
    await skipOccupationOnboardingIfPresent();
    await clickTestIdByDom(TID_TASK_SETTINGS_BUTTON);
    await $(`[data-testid="${TID_SETTINGS_PAGE}"]`).waitForDisplayed({ timeout: 20000 });
    await clickTestIdByDom(testId(TID_SETTINGS_SECTION_NAV, "modelProvider"));
  });

  after(async () => {
    await new Promise<void>((resolve) => server?.close(() => resolve()));
    await clearAppData();
  });

  it("DISCOVERY-E2E-01: an empty custom provider probes /models and offers what it found", async function () {
    this.timeout(60000);
    await (await visibleNav(`custom:${PROVIDER_ID}`)).click();
    const offer = await $(`[data-testid="${TID_MODEL_PROVIDER_DISCOVERY_OFFER}"]`);
    await offer.waitForDisplayed({ timeout: 20000 });
    await expect(offer).toHaveText(expect.stringContaining("2"));
    assert.ok(
      authHeaders.includes(`Bearer ${API_KEY}`),
      "the probe must send the provider key as a bearer token",
    );
  });

  it("DISCOVERY-E2E-02: the picker adds only the checked models to provider_config.json", async function () {
    this.timeout(60000);
    await (await $(`[data-testid="${TID_MODEL_PROVIDER_DISCOVERY_CHOOSE_BUTTON}"]`)).click();
    await $(`[data-testid="${TID_MODEL_PROVIDER_DISCOVERY_DIALOG}"]`).waitForDisplayed({
      timeout: 20000,
    });
    await (await $(rowSelector("e2e-coder"))).waitForDisplayed({ timeout: 20000 });
    // Every new model starts checked; leave e2e-small out.
    await (await $(`${rowSelector("e2e-small")} button[role="checkbox"]`)).click();
    await (await $(`[data-testid="${TID_MODEL_PROVIDER_DISCOVERY_ADD_BUTTON}"]`)).click();

    await browser.waitUntil(async () => (await readProviderModels())?.length === 1, {
      timeout: 20000,
      timeoutMsg: "the checked model was not written to the provider",
    });
    assert.deepEqual(await readProviderModels(), ["e2e-coder"]);
    await $(`[data-testid="${TID_MODEL_PROVIDER_DISCOVERY_DIALOG}"]`).waitForDisplayed({
      reverse: true,
      timeout: 10000,
    });
  });
});
