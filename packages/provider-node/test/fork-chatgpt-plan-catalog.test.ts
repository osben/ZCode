import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  FORK_CHATGPT_PLAN_MODEL_RULES,
  FORK_CHATGPT_PLAN_PROVIDER_RULE,
  withForkChatGptPlanEntries,
} from "../src/zcode-builtin-release.js";
import { createNodeZCodeBuiltinProviderConfigSource } from "../src/zcode-builtin-provider-config-source.js";
import { decodeZCodeBuiltinRelease } from "../src/zcode-builtin-release.js";

const repoCatalogPath = join(import.meta.dirname, "../../../config/provider/zcode-builtin.json");
const CHATGPT = "account:chatgpt-plan";

type RawRelease = {
  schemaVersion: number;
  revision: number;
  config: {
    providerConfigRules: { providerRules: { providerId: string }[] };
    modelConfigRules: { builtinProviderModelRules: { providerId: string; modelId: string }[] };
  };
};

async function repoCatalog(): Promise<RawRelease> {
  return JSON.parse(await readFile(repoCatalogPath, "utf8")) as RawRelease;
}

/** The repository catalog as the upstream control plane serves it: no ChatGPT entries, newer revision. */
async function upstreamLikeCatalog(revision: number): Promise<RawRelease> {
  const raw = await repoCatalog();
  raw.revision = revision;
  raw.config.providerConfigRules.providerRules =
    raw.config.providerConfigRules.providerRules.filter((rule) => rule.providerId !== CHATGPT);
  raw.config.modelConfigRules.builtinProviderModelRules =
    raw.config.modelConfigRules.builtinProviderModelRules.filter(
      (rule) => rule.providerId !== CHATGPT,
    );
  return raw;
}

describe("fork ChatGPT plan catalog entries", () => {
  const dirs: string[] = [];
  afterEach(async () => {
    await Promise.all(dirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
  });

  it("mirrors the entries of config/provider/zcode-builtin.json", async () => {
    const raw = await repoCatalog();
    expect(
      raw.config.providerConfigRules.providerRules.find((rule) => rule.providerId === CHATGPT),
    ).toEqual(FORK_CHATGPT_PLAN_PROVIDER_RULE);
    expect(
      raw.config.modelConfigRules.builtinProviderModelRules.filter(
        (rule) => rule.providerId === CHATGPT,
      ),
    ).toEqual(FORK_CHATGPT_PLAN_MODEL_RULES);
  });

  it("adds the entries to a release that lacks them and keeps the revision", async () => {
    const release = decodeZCodeBuiltinRelease(await upstreamLikeCatalog(49));
    expect(release.revision).toBe(49);
    expect(release.config.providers.has(CHATGPT)).toBe(true);
  });

  it("leaves a release that already has the entries unchanged", async () => {
    const raw = await repoCatalog();
    const result = withForkChatGptPlanEntries(raw.config);
    expect(result.added).toBe(false);
    expect(result.config).toBe(raw.config);
  });

  it("replaces stale ChatGPT rules with the fork table", async () => {
    const raw = await upstreamLikeCatalog(49);
    // An Active cache written by an earlier fork build: old model list, no reasoning specs.
    raw.config.providerConfigRules.providerRules.push({
      ...FORK_CHATGPT_PLAN_PROVIDER_RULE,
      providerName: "Old",
    });
    raw.config.modelConfigRules.builtinProviderModelRules.push({
      providerId: CHATGPT,
      modelId: "gpt-5.5",
    });
    const result = withForkChatGptPlanEntries(raw.config);
    expect(result.added).toBe(true);
    const config = result.config as RawRelease["config"];
    expect(
      config.providerConfigRules.providerRules.filter((rule) => rule.providerId === CHATGPT),
    ).toEqual([FORK_CHATGPT_PLAN_PROVIDER_RULE]);
    expect(
      config.modelConfigRules.builtinProviderModelRules.filter(
        (rule) => rule.providerId === CHATGPT,
      ),
    ).toEqual(FORK_CHATGPT_PLAN_MODEL_RULES);
  });

  it("lists the server's models with reasoning levels", () => {
    expect(FORK_CHATGPT_PLAN_PROVIDER_RULE.config.builtinModelIds).toEqual([
      "gpt-6.2-sol",
      "gpt-6.2-astra",
      "gpt-6.1-terra",
      "gpt-6.1-sol",
      "gpt-6-astra",
      "gpt-6-sol",
      "gpt-6-luna",
      "gpt-5.6-sol",
      "gpt-5.6-terra",
      "gpt-5.6-luna",
    ]);
    expect(FORK_CHATGPT_PLAN_MODEL_RULES.map((rule) => rule.modelId)).toEqual(
      FORK_CHATGPT_PLAN_PROVIDER_RULE.config.builtinModelIds,
    );
    const mediumDefault = new Set(["gpt-6-sol", "gpt-6-luna", "gpt-5.6-terra", "gpt-5.6-luna"]);
    const longContext = new Set(["gpt-6.2-sol", "gpt-6.1-terra", "gpt-6.1-sol"]);
    for (const rule of FORK_CHATGPT_PLAN_MODEL_RULES) {
      expect(rule.config.optionSpecs.reasoningLevel).toEqual({
        values: ["low", "medium", "high", "xhigh"],
        default: mediumDefault.has(rule.modelId) ? "medium" : "low",
        map: '{\n  "reasoning": {\n    "effort": reasoningLevel\n  }\n}',
      });
      expect(rule.config.properties.contextWindow).toBe(
        longContext.has(rule.modelId) ? 500_000 : 272_000,
      );
    }
  });

  it("publishes ChatGPT from a newer Active cache without it and rewrites the cache", async () => {
    const dir = await mkdtemp(join(tmpdir(), "fork-chatgpt-catalog-"));
    dirs.push(dir);
    const activeFilePath = join(dir, "active", "zcode-builtin.json");
    const bundledFilePath = join(dir, "bundled.json");
    await writeFile(bundledFilePath, JSON.stringify(await repoCatalog()));
    const source = createNodeZCodeBuiltinProviderConfigSource({
      bundledFilePath,
      activeFilePath,
      watch: false,
    });
    await source.applyRemoteRelease(decodeZCodeBuiltinRelease(await upstreamLikeCatalog(49)));
    // A cache written by an earlier build, before the entries were added.
    await writeFile(activeFilePath, JSON.stringify(await upstreamLikeCatalog(49)));

    const snapshot = await source.read();
    expect(snapshot.revision).toMatch(/^zcode-builtin:49:/);
    expect(snapshot.providers.has(CHATGPT)).toBe(true);
    const onDisk = JSON.parse(await readFile(activeFilePath, "utf8")) as RawRelease;
    expect(onDisk.revision).toBe(49);
    expect(
      onDisk.config.providerConfigRules.providerRules.map((rule) => rule.providerId),
    ).toContain(CHATGPT);
    source.dispose();
  });
});
