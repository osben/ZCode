// Shared paths and helpers of the dream goldens generator (see project-memory-dream-goldens.ts).
import { copyFileSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
export const root = join(here, "../..");
export const nodeCore = join(root, "apps/zcode-cli/packages/core/src");
export const memoryGolden = join(root, "packages/rust-cli/crates/memory/tests/golden");
export const prompts = join(root, "packages/rust-cli/prompts/system");

export function write(path: string, value: unknown): void {
  writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`);
}

/** Loads a private-function copy of a Node file: the file text plus one export line, imported from beside the original. */
export async function loadWithExports<T>(
  relative: string,
  names: string[],
): Promise<{ module: T; cleanup: () => void }> {
  const source = join(nodeCore, relative);
  const shim = join(dirname(source), `.dream-golden-shim-${names[0]}.ts`);
  copyFileSync(source, shim);
  writeFileSync(shim, `${readFileSync(shim, "utf8")}\nexport { ${names.join(", ")} };\n`);
  const module = (await import(pathToFileURL(shim).href)) as T;
  return { module, cleanup: () => rmSync(shim, { force: true }) };
}
