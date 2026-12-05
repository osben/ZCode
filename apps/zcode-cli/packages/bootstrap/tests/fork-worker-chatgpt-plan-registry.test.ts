// Fork: the Desktop Node worker derives ChatGPT plan providers through the Host cipher bridge
// (specs/fork-chatgpt-live-model-catalog.md rules 21 to 24).
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { ChatgptAccountAccessConfig, ProviderConfig, ProviderConfigMap } from "@zcode/provider";
import {
  ZCODE_BUILTIN_PROVIDER_CONFIG_FILE_ENV,
  ZCODE_PERSONAL_PROVIDER_CONFIG_FILE_ENV,
} from "@zcode/provider-node";
import {
  SIWC_ACCOUNT_INDEX_CREDENTIAL_KEY,
  SIWC_LEGACY_CREDENTIAL_KEYS,
  buildChatGptPlanAccountProviderId,
  buildChatGptPlanModelCatalogCredentialKey,
  buildSiwcAccountCredentialKeys,
  serializeChatGptPlanModelCatalog,
} from "@zcode/shared";
import type { CredentialCipher } from "@zcode/shared/credential-security";
import { createSystemCredentialCipher } from "@zcode/shared/credential-security";
import { createSharedZCodeCredentialStore } from "@zcode/adapters/auth";
import { afterEach, describe, expect, it } from "vitest";
import { startProcessProviderRegistryRuntime } from "../src/app/process-provider-registry-runtime.js";

const ACCOUNT_KEY = "0123456789abcdef";
const LIVE_ONLY_SLUG = "gpt-6-nova";
const temporaryDirectories: string[] = [];

afterEach(async () => {
  await Promise.all(
    temporaryDirectories.splice(0).map((dir) => rm(dir, { force: true, recursive: true })),
  );
});

/** A Host-bridge stand-in: rejects until the Host "connects", then delegates to a test cipher. */
function gatedCipher(inner: CredentialCipher) {
  let open = false;
  const calls = { encrypt: 0, decrypt: 0 };
  const cipher: CredentialCipher = {
    // Same rule as the Host bridge: every value that is not enc:v2 counts as legacy. The fixture
    // adds one plain legacy value, so a worker store that honored this would rewrite the file.
    needsMigration: (value) => !value.startsWith("enc:v2:"),
    encrypt(value) {
      calls.encrypt += 1;
      if (!open) throw new Error("Credential cipher host is unavailable");
      return inner.encrypt(value);
    },
    decrypt(value) {
      calls.decrypt += 1;
      if (!open) throw new Error("Credential cipher host is unavailable");
      return inner.decrypt(value);
    },
  };
  return {
    cipher,
    calls,
    connect() {
      open = true;
    },
  };
}

async function setup() {
  const root = await mkdtemp(join(tmpdir(), "zcode-worker-chatgpt-"));
  temporaryDirectories.push(root);
  const builtin = await readFile(
    new URL("../../../../../config/provider/zcode-builtin.json", import.meta.url),
    "utf8",
  );
  const builtinFile = join(root, "builtin.json");
  await writeFile(builtinFile, builtin);
  const credentialsFile = join(root, ".zcode", "v2", "credentials.json");
  const inner = createSystemCredentialCipher({
    env: { ZCODE_CREDENTIAL_SECRET: "worker-chatgpt-test" },
    filePath: credentialsFile,
  });
  // The Host side writes the fixture with the same key the bridge uses.
  const hostStore = createSharedZCodeCredentialStore({ filePath: credentialsFile, cipher: inner });
  const keys = buildSiwcAccountCredentialKeys(ACCOUNT_KEY);
  await hostStore.saveMany({
    [SIWC_ACCOUNT_INDEX_CREDENTIAL_KEY]: JSON.stringify([
      { accountKey: ACCOUNT_KEY, sub: "fixture-sub", email: null, name: "Fixture", addedAt: "" },
    ]),
    [keys.accessToken]: "fixture-access",
    [keys.refreshToken]: "fixture-refresh",
    [keys.scopes]: "openid chatgpt.tokens.use.direct",
    [buildChatGptPlanModelCatalogCredentialKey(ACCOUNT_KEY)]: serializeChatGptPlanModelCatalog([
      { slug: "gpt-6-luna", reasoningLevels: ["low", "medium"], defaultReasoningLevel: "low" },
      { slug: LIVE_ONLY_SLUG, contextWindow: 400_000 },
    ]),
    // A legacy flat credential: a worker that ran the migration would rewrite the file.
    [SIWC_LEGACY_CREDENTIAL_KEYS.userInfo]: JSON.stringify({ sub: "legacy-sub" }),
  });
  // A pre-v2 value (old builds stored some entries in plain text). The Host bridge reports it as
  // needing migration, so a worker store that honored needsMigration would rewrite the file.
  const raw = JSON.parse(await readFile(credentialsFile, "utf8")) as Record<string, string>;
  raw["fixture:legacy"] = "legacy-plain-value";
  await writeFile(credentialsFile, JSON.stringify(raw, null, 2));
  const env = {
    [ZCODE_BUILTIN_PROVIDER_CONFIG_FILE_ENV]: builtinFile,
    [ZCODE_PERSONAL_PROVIDER_CONFIG_FILE_ENV]: join(root, "personal.json"),
    ZCODE_CREDENTIALS_FILE: credentialsFile,
    ZCODE_DATA_BASE_DIR: root,
  };
  return { env, credentialsFile, bridge: gatedCipher(inner) };
}

function chatGptAccountSnapshot(basedOnZCodeBuiltinRevision: string) {
  const providerId = buildChatGptPlanAccountProviderId(ACCOUNT_KEY);
  return {
    revision: "account-chatgpt-1",
    basedOnZCodeBuiltinRevision,
    providers: new ProviderConfigMap([
      [providerId, new ProviderConfig({ access: new ChatgptAccountAccessConfig({ entitled: true }) })],
    ]),
    states: { [providerId]: { availability: "available", entitled: true, current: true } },
  } as const;
}

describe("Desktop worker ChatGPT plan registry (fork)", () => {
  it("derives the account through the Host cipher once the Host delivers accounts", async () => {
    const { env, credentialsFile, bridge } = await setup();
    const before = await readFile(credentialsFile, "utf8");
    const runtime = await startProcessProviderRegistryRuntime(env, {
      credentialCipher: bridge.cipher,
    });
    const providerId = buildChatGptPlanAccountProviderId(ACCOUNT_KEY);
    try {
      // Before the Host connects the bridge rejects: fail closed, no ChatGPT entries.
      expect(bridge.calls.decrypt).toBeGreaterThan(0);
      expect(runtime.snapshot.sourceRevisions.config).not.toContain("#chatgpt:");

      bridge.connect();
      await runtime.syncAccountProviderConfig(
        chatGptAccountSnapshot(runtime.snapshot.config.zcodeBuiltinRevision) as never,
      );

      const snapshot = runtime.runtime.registryService.getSnapshot()!;
      expect(snapshot.sourceRevisions.config).toContain("#chatgpt:");
      const provider = runtime.runtime.registryService.getProvider(providerId);
      expect(provider?.config).toMatchObject({ builtinModelIds: ["gpt-6-luna", LIVE_ONLY_SLUG] });
      expect(runtime.runtime.registryService.getModel(providerId, "gpt-6-luna")).toBeDefined();
      expect(runtime.runtime.registryService.getModel(providerId, LIVE_ONLY_SLUG)).toBeDefined();

      // The Desktop worker never writes credentials (no legacy migration, no encrypt).
      expect(bridge.calls.encrypt).toBe(0);
      expect(await readFile(credentialsFile, "utf8")).toBe(before);
    } finally {
      runtime.dispose();
    }
  });

  it("never rewrites legacy Host credentials when the Host is already connected", async () => {
    const { env, credentialsFile, bridge } = await setup();
    const before = await readFile(credentialsFile, "utf8");
    expect(before).toContain("legacy-plain-value");
    bridge.connect();
    const runtime = await startProcessProviderRegistryRuntime(env, {
      credentialCipher: bridge.cipher,
    });
    try {
      expect(bridge.calls.decrypt).toBeGreaterThan(0);
      expect(runtime.snapshot.sourceRevisions.config).toContain("#chatgpt:");
      expect(bridge.calls.encrypt).toBe(0);
      expect(await readFile(credentialsFile, "utf8")).toBe(before);
    } finally {
      runtime.dispose();
    }
  });
});
