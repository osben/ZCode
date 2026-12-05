import { spawn } from "node:child_process";
import {
  DEFAULT_GIT_DISCOVERY_TIMEOUT_MS,
  getGitBinaryCandidates,
  getGitCommandEnv,
} from "../config.js";
import { parseGitVersion, type GitVersion } from "./gitFilterGuard.js";

export interface GitEnvironmentProvider {
  resolveGitBinary(): Promise<string | null>;
  /** Version of the resolved binary; null when unknown. Optional so test doubles can omit it. */
  resolveGitVersion?(): Promise<GitVersion | null>;
  createCommandEnv(): NodeJS.ProcessEnv;
}

async function probeGitCandidate(
  candidate: string,
  env: NodeJS.ProcessEnv,
): Promise<{ ok: boolean; version: GitVersion | null }> {
  return await new Promise((resolve) => {
    let output = "";
    const child = spawn(candidate, ["--version"], {
      env,
      stdio: ["ignore", "pipe", "ignore"],
      windowsHide: true,
    });
    child.stdout?.on("data", (chunk: Buffer) => {
      if (output.length < 4096) output += chunk.toString("utf-8");
    });

    const timer = setTimeout(() => {
      child.kill();
      resolve({ ok: false, version: null });
    }, DEFAULT_GIT_DISCOVERY_TIMEOUT_MS);

    child.once("error", () => {
      clearTimeout(timer);
      resolve({ ok: false, version: null });
    });
    child.once("close", (code) => {
      clearTimeout(timer);
      resolve({
        ok: code === 0,
        version: code === 0 ? parseGitVersion(output) : null,
      });
    });
  });
}

export function createGitEnvironmentProvider(): GitEnvironmentProvider {
  let cachedGitBinaryPromise: Promise<{
    binary: string | null;
    version: GitVersion | null;
  }> | null = null;

  function resolveInstallation() {
    if (cachedGitBinaryPromise) return cachedGitBinaryPromise;
    const env = getGitCommandEnv();
    // Git binary detection rarely changes within a session.
    // Cache the first result to avoid running `git --version` for every Git RPC.
    cachedGitBinaryPromise = (async () => {
      for (const candidate of getGitBinaryCandidates()) {
        const probe = await probeGitCandidate(candidate, env);
        if (probe.ok) return { binary: candidate, version: probe.version };
      }
      return { binary: null, version: null };
    })();
    return cachedGitBinaryPromise;
  }

  return {
    async resolveGitBinary(): Promise<string | null> {
      return (await resolveInstallation()).binary;
    },

    async resolveGitVersion(): Promise<GitVersion | null> {
      return (await resolveInstallation()).version;
    },

    createCommandEnv(): NodeJS.ProcessEnv {
      return getGitCommandEnv();
    },
  };
}
