// ============================================================
// Node Skill Adapter
// ============================================================

import { open, readFile, realpath, stat } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import type {
  SkillContent,
  SkillDiagnostic,
  SkillLoadOutcome,
  SkillLoadRequest,
  SkillMetadata,
  SkillOperationOptions,
  SkillPort,
  SkillRoot,
} from "@zcode/contracts";
import { SkillNotFoundError } from "@zcode/contracts";
import { resolveDefaultSkillRoots, type SkillRootResolutionOptions } from "./roots.js";
import { scanSkillFilesUnderRoot, type ScanSkillFilesOptions } from "./scan.js";

const MAX_DESCRIPTION_LENGTH = 1024;
const SAFE_FRONTMATTER_KEYS = new Set([
  "name",
  "description",
  "when_to_use",
  "license",
  "metadata",
]);
const DEFAULT_MAX_SKILL_BYTES = 100_000;
const MAX_PLUGIN_MANIFEST_SEARCH_DEPTH = 5;
const PLUGIN_MANIFEST_RELATIVE_PATHS = [
  ".zcode-plugin/plugin.json",
  ".claude-plugin/plugin.json",
  ".codex-plugin/plugin.json",
  ".cursor-plugin/plugin.json",
] as const;

export interface NodeSkillAdapterOptions extends SkillRootResolutionOptions {
  // Set of disabled SKILL.md absolute paths (from skill.<path>.enable=false in config.json).
  // Matching skills are removed during discovery so discover/load/inspect stay consistent.
  disabledPaths?: Iterable<string>;
  /** 跨实例共用的插件名缓存：实时目录每次重读都新建 adapter，传同一份避免重复向上查找 manifest。 */
  pluginNameCache?: Map<string, Promise<string | undefined>>;
}

export class NodeSkillAdapter implements SkillPort {
  private readonly disabledPathList: string[];
  private disabledPaths?: Promise<ReadonlySet<string>>;
  private readonly pluginNameBySkillRoot: Map<string, Promise<string | undefined>>;

  constructor(private readonly options: NodeSkillAdapterOptions = {}) {
    this.disabledPathList = Array.from(options.disabledPaths ?? []);
    this.pluginNameBySkillRoot = options.pluginNameCache ?? new Map();
  }

  async discoverSkills(
    request: { workingDirectory: string; roots?: SkillRoot[] },
    options?: SkillOperationOptions,
  ): Promise<SkillLoadOutcome> {
    throwIfAborted(options);

    const workingDirectory = resolve(request.workingDirectory);
    const roots = request.roots ?? (await resolveDefaultSkillRoots(workingDirectory, this.options));
    const diagnostics: SkillDiagnostic[] = [];
    const selected = new Map<string, SkillMetadata>();
    let totalDiscovered = 0;

    for (const root of roots.toSorted((a, b) => a.priority - b.priority)) {
      throwIfAborted(options);
      const skillPaths = await this.skillFilesUnderRoot(root, diagnostics);
      for (const path of skillPaths) {
        throwIfAborted(options);
        const parsed = await this.parseSkill(path, root, diagnostics);
        if (!parsed) continue;
        if (await this.isDisabledSkillPath(parsed.path)) continue;
        totalDiscovered++;
        // Skills with the same name may come from different ecosystems or versions; deduplicate by
        // path, which identifies an installation, rather than by name alone.
        if (selected.has(parsed.path)) {
          continue;
        }
        selected.set(parsed.path, parsed);
      }
    }

    return {
      skills: Array.from(selected.values()).toSorted((a, b) => a.name.localeCompare(b.name)),
      diagnostics,
      totalDiscovered,
    };
  }

  async loadSkill(request: SkillLoadRequest, options?: SkillOperationOptions): Promise<SkillContent> {
    throwIfAborted(options);

    const outcome = await this.discoverSkills(
      {
        workingDirectory: request.workingDirectory,
        roots: request.roots,
      },
      options,
    );
    // A path grant names one physical file: select by identity so a same-named skill earlier in
    // root order cannot shadow it. Without a path, keep the historical first name match.
    const metadata =
      request.path === undefined
        ? outcome.skills.find((skill) => matchesSkillRequest(skill, request.name))
        : await findSkillByIdentity(outcome.skills, request.path);
    if (!metadata) {
      throw new SkillNotFoundError(request.name);
    }

    return readSkillContent(metadata, request.maxBytes);
  }

  private async skillFilesUnderRoot(
    skillRoot: SkillRoot,
    diagnostics: SkillDiagnostic[],
  ): Promise<string[]> {
    try {
      return await scanSkillRoot(skillRoot, {
        // Plugin roots are untrusted and reported by the plugin layer; only user and project roots
        // turn an unreadable child entry into a diagnostic. ENOTDIR just means "not a skill dir".
        onEntryError:
          skillRoot.source === "plugin"
            ? undefined
            : (entryPath, error) => {
                if (errorCode(error) === "ENOTDIR") return;
                diagnostics.push({
                  code: "skill_scan_failed",
                  severity: "warning",
                  message:
                    error instanceof Error
                      ? error.message
                      : `Failed to scan skill directory: ${entryPath}`,
                  path: entryPath,
                });
              },
      });
    } catch (error) {
      if (isNotFoundError(error)) {
        return [];
      }
      diagnostics.push({
        code: "skill_scan_failed",
        severity: "warning",
        message:
          error instanceof Error ? error.message : `Failed to scan skill root: ${skillRoot.path}`,
        path: skillRoot.path,
      });
      return [];
    }
  }

  private async parseSkill(
    path: string,
    root: SkillRoot,
    diagnostics: SkillDiagnostic[],
  ): Promise<SkillMetadata | null> {
    let rawContent: string;
    try {
      rawContent = await readFile(path, "utf8");
    } catch (error) {
      if (isNotFoundError(error)) return null;
      diagnostics.push({
        code: "skill_read_failed",
        severity: "warning",
        message: error instanceof Error ? error.message : `Failed to read skill: ${path}`,
        path,
      });
      return null;
    }

    const frontmatter = extractFrontmatter(rawContent);
    // Handwritten skills without frontmatter can still load by directory name, avoiding errors in
    // Settings/CLI that provide no useful repair guidance.
    const parsed = frontmatter
      ? parseFlatYaml(frontmatter, path, diagnostics)
      : { values: {}, keys: [] };
    const name =
      parseScalar(parsed.values.name) ?? (frontmatter ? undefined : basename(dirname(path)));
    if (!name) {
      diagnostics.push({
        code: "skill_missing_name",
        severity: "error",
        message: `Skill frontmatter must include a name: ${path}`,
        path,
      });
      return null;
    }
    const rawDescription = parseScalar(parsed.values.description);
    if (!rawDescription && frontmatter) {
      diagnostics.push({
        code: "skill_missing_description",
        severity: "error",
        message: `Skill frontmatter must include a description: ${path}`,
        path,
        skillName: name,
      });
      return null;
    }
    const description = rawDescription ?? "";
    if (description.length > MAX_DESCRIPTION_LENGTH) {
      diagnostics.push({
        code: "skill_description_too_long",
        severity: "error",
        message: `Skill description is too long: ${name}`,
        path,
        skillName: name,
      });
      return null;
    }

    // Third-party/older skills often include extension fields such as version and homepage.
    // These fields do not affect loading, so do not expose them as warnings; retain only the
    // conservative safeToAutoLoad check.
    const pluginAlias = await this.resolvePluginSkillAlias(name, root);

    return {
      name,
      description,
      whenToUse: parseScalar(parsed.values.when_to_use),
      ...pluginAlias,
      ...(root.namespace ? { qualifiedName: `${root.namespace}/${name}` } : {}),
      path,
      identity: await canonicalSkillIdentity(path),
      directory: dirname(path),
      rootPath: root.path,
      scope: root.scope,
      source: root.source,
      safeToAutoLoad: parsed.keys.every((key) => SAFE_FRONTMATTER_KEYS.has(key)),
      frontmatterKeys: parsed.keys,
      policy: {
        allowImplicitInvocation: true,
      },
    };
  }

  private async isDisabledSkillPath(path: string): Promise<boolean> {
    const disabledPaths = await this.resolveDisabledPaths();
    const resolvedPath = resolve(path);
    if (disabledPaths.has(resolvedPath)) {
      return true;
    }
    const canonicalPath = await realpath(resolvedPath).catch(() => resolvedPath);
    // The UI may write a symlink target's real path to config while the agent scans through the
    // linked path in ~/.zcode/skills. Compare both the scanned path and real path so the same
    // SKILL.md cannot bypass the disable switch because of different path forms.
    return disabledPaths.has(canonicalPath);
  }

  /** Disabled paths are registered together with their real paths once; resolved asynchronously on first check. */
  private resolveDisabledPaths(): Promise<ReadonlySet<string>> {
    // Fix reason: the constructor used to resolve disabled paths with realpathSync. A live directory builds a new
    // adapter on every re-read, so the sync IO repeated with each re-read and blocked the event loop. Now resolved
    // asynchronously on the first check, with the same result.
    this.disabledPaths ??= Promise.all(
      this.disabledPathList.map(async (path) => {
        const resolvedPath = resolve(path);
        const canonicalPath = await realpath(resolvedPath).catch(() => undefined);
        return canonicalPath && canonicalPath !== resolvedPath
          ? [resolvedPath, canonicalPath]
          : [resolvedPath];
      }),
    ).then((paths) => new Set(paths.flat()));
    return this.disabledPaths;
  }

  private async resolvePluginSkillAlias(
    skillName: string,
    root: SkillRoot,
  ): Promise<Pick<SkillMetadata, "pluginId" | "pluginName" | "qualifiedName"> | undefined> {
    if (root.source !== "plugin") return undefined;
    const pluginName = await this.resolvePluginName(root);
    if (!pluginName) return undefined;

    return {
      ...(root.pluginId ? { pluginId: root.pluginId } : {}),
      pluginName,
      qualifiedName: `${pluginName}:${skillName}`,
    };
  }

  private async resolvePluginName(root: SkillRoot): Promise<string | undefined> {
    const resolvedRoot = resolve(root.path);
    // 缓存可跨重读共用：键带 pluginId，inline 插件原地改名后 id 变化，不沿用旧名。
    const key = `${root.pluginId ?? ""}\0${resolvedRoot}`;
    let cached = this.pluginNameBySkillRoot.get(key);
    if (!cached) {
      const pending = readPluginNameForSkillRoot(resolvedRoot);
      this.pluginNameBySkillRoot.set(key, pending);
      // 没读到名字（例如 manifest 正在写入）不留缓存，下次重读再查。
      void pending.then((name) => {
        if (name === undefined) this.pluginNameBySkillRoot.delete(key);
      });
      cached = pending;
    }
    return cached;
  }
}

export function createNodeSkillAdapter(options: NodeSkillAdapterOptions = {}): NodeSkillAdapter {
  return new NodeSkillAdapter(options);
}

/**
 * 按来源扫描一个 skill 根。发现阶段与实时目录读插件正文前的检查共用这一条规则。
 * manifest 的 skills 项既可指向单个技能目录，也可指向包含多个技能的根目录。
 * 插件单技能入口不再隐式带入子技能；用户级、项目级根保留原扫描范围。
 * 信任边界：plugin-scope 内容不可信，不跟随符号链接（目录级与文件级逃逸
 * 一并拒绝）；用户级根保持跟随，symlink 技能导入能力不变。
 */
export function scanSkillRoot(
  root: Pick<SkillRoot, "path" | "source">,
  options: Pick<ScanSkillFilesOptions, "onEntryError"> = {},
): Promise<string[]> {
  return scanSkillFilesUnderRoot(root.path, {
    ...options,
    followSymbolicLinks: root.source !== "plugin",
    stopAtSkill: root.source === "plugin",
  });
}

/** 读取已解析 skill 的正文：去掉 frontmatter，超过上限时只读前 maxBytes 字节。 */
export async function readSkillContent(
  metadata: SkillMetadata,
  maxBytes = DEFAULT_MAX_SKILL_BYTES,
): Promise<SkillContent> {
  const info = await stat(metadata.path);
  const truncated = info.size > maxBytes;
  const buffer = truncated
    ? await readFirstBytes(metadata.path, maxBytes)
    : await readFile(metadata.path);
  const rawContent = buffer.toString("utf8");
  const content = stripFrontmatter(rawContent).trim();

  return {
    metadata,
    content,
    baseDirectory: metadata.directory,
    bytesRead: buffer.byteLength,
    sizeBytes: info.size,
    truncated,
  };
}

function extractFrontmatter(content: string): string | null {
  const normalized = content.replace(/^\uFEFF/, "");
  if (!normalized.startsWith("---")) return null;
  const lines = normalized.split(/\r?\n/);
  if (lines[0]?.trim() !== "---") return null;
  const endIndex = lines.findIndex((line, index) => index > 0 && line.trim() === "---");
  if (endIndex <= 0) return null;
  return lines.slice(1, endIndex).join("\n");
}

function stripFrontmatter(content: string): string {
  const normalized = content.replace(/^\uFEFF/, "");
  if (!normalized.startsWith("---")) return content;
  const lines = normalized.split(/\r?\n/);
  const endIndex = lines.findIndex((line, index) => index > 0 && line.trim() === "---");
  if (endIndex <= 0) return content;
  return lines.slice(endIndex + 1).join("\n");
}

function parseFlatYaml(
  frontmatter: string,
  path: string,
  diagnostics: SkillDiagnostic[],
): { values: Record<string, string>; keys: string[] } {
  const values: Record<string, string> = {};
  const keys: string[] = [];
  const lines = frontmatter.split(/\r?\n/);

  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index] ?? "";
    if (line.trim().length === 0 || line.trim().startsWith("#")) continue;
    if (/^\s/.test(line)) continue;

    const separator = line.indexOf(":");
    if (separator <= 0) {
      diagnostics.push({
        code: "skill_invalid_frontmatter",
        severity: "warning",
        message: `Invalid frontmatter line ${index + 1} in ${basename(path)}`,
        path,
      });
      continue;
    }

    const key = line.slice(0, separator).trim();
    const value = line.slice(separator + 1).trim();
    keys.push(key);
    const blockStyle = parseBlockScalarStyle(value);
    if (blockStyle) {
      // On the Agent side, reading only the top-level `description: >` skips subsequent indented
      // lines, leaving only `>` when a valid multiline trigger description from `.agents/skills`
      // is injected into the model prompt.
      const block = readBlockScalar(lines, index + 1, blockStyle);
      values[key] = block.value;
      index = block.nextIndex - 1;
    } else {
      values[key] = value;
    }
  }

  return { values, keys };
}

function parseBlockScalarStyle(value: string): "folded" | "literal" | null {
  if (/^>[+-]?$/.test(value)) return "folded";
  if (/^\|[+-]?$/.test(value)) return "literal";
  return null;
}

function readBlockScalar(
  lines: string[],
  startIndex: number,
  style: "folded" | "literal",
): { value: string; nextIndex: number } {
  const rawLines: string[] = [];
  let index = startIndex;
  while (index < lines.length) {
    const line = lines[index] ?? "";
    if (line.trim().length > 0 && !/^\s/.test(line)) {
      break;
    }
    rawLines.push(line);
    index += 1;
  }

  const indent = rawLines.reduce<number | null>((current, line) => {
    if (line.trim().length === 0) return current;
    const lineIndent = leadingWhitespaceLength(line);
    return current === null ? lineIndent : Math.min(current, lineIndent);
  }, null);
  const contentLines = rawLines.map((line) =>
    line.trim().length === 0 ? "" : line.slice(indent ?? 0),
  );
  return {
    value: style === "folded" ? foldBlockScalarLines(contentLines) : contentLines.join("\n").trim(),
    nextIndex: index,
  };
}

function leadingWhitespaceLength(value: string): number {
  const match = /^(\s*)/.exec(value);
  return match?.[1]?.length ?? 0;
}

function foldBlockScalarLines(lines: string[]): string {
  const paragraphs: string[] = [];
  let current: string[] = [];
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.length === 0) {
      if (current.length > 0) {
        paragraphs.push(current.join(" "));
        current = [];
      }
      continue;
    }
    current.push(trimmed);
  }
  if (current.length > 0) {
    paragraphs.push(current.join(" "));
  }
  return paragraphs.join("\n").trim();
}

function parseScalar(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  const trimmed = value.trim();
  if (trimmed.length === 0) return undefined;
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("'") && trimmed.endsWith("'"))
  ) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

export function matchesSkillRequest(skill: SkillMetadata, requestName: string): boolean {
  return skill.name === requestName || skill.qualifiedName === requestName;
}

async function findSkillByIdentity(
  skills: SkillMetadata[],
  path: string,
): Promise<SkillMetadata | undefined> {
  const identity = await canonicalSkillIdentity(path);
  for (const skill of skills) {
    if ((skill.identity ?? (await canonicalSkillIdentity(skill.path))) === identity) {
      return skill;
    }
  }
  return undefined;
}

// The single owner of the skill identity rule (specs/subagent-skill-identity.md); core only
// compares the `identity` this sets. Exported for the identity unit tests.
export async function canonicalSkillIdentity(
  path: string,
  platform: NodeJS.Platform = process.platform,
): Promise<string> {
  const resolvedPath = resolve(path);
  let realPath: string;
  try {
    realPath = await realpath(resolvedPath);
  } catch {
    realPath = resolvedPath;
  }
  return platform === "win32" ? realPath.toLowerCase() : realPath;
}

async function readPluginNameForSkillRoot(skillRootPath: string): Promise<string | undefined> {
  let current = resolve(skillRootPath);
  for (let depth = 0; depth <= MAX_PLUGIN_MANIFEST_SEARCH_DEPTH; depth++) {
    for (const relativePath of PLUGIN_MANIFEST_RELATIVE_PATHS) {
      const pluginName = await readPluginNameFromManifest(join(current, relativePath));
      if (pluginName) return pluginName;
    }

    const parent = dirname(current);
    if (parent === current) break;
    current = parent;
  }
  return undefined;
}

async function readPluginNameFromManifest(manifestPath: string): Promise<string | undefined> {
  try {
    const manifest = JSON.parse(await readFile(manifestPath, "utf8")) as { name?: unknown };
    return typeof manifest.name === "string" && manifest.name.trim().length > 0
      ? manifest.name.trim()
      : undefined;
  } catch (error) {
    if (isNotFoundError(error)) return undefined;
    return undefined;
  }
}

async function readFirstBytes(path: string, maxBytes: number): Promise<Buffer> {
  const handle = await open(path, "r");
  try {
    const buffer = Buffer.alloc(Math.max(0, maxBytes));
    const { bytesRead } = await handle.read(buffer, 0, buffer.byteLength, 0);
    return buffer.subarray(0, bytesRead);
  } finally {
    await handle.close();
  }
}

export function isNotFoundError(error: unknown): boolean {
  return errorCode(error) === "ENOENT";
}

function errorCode(error: unknown): unknown {
  return typeof error === "object" && error !== null && "code" in error
    ? (error as { code?: unknown }).code
    : undefined;
}

export function throwIfAborted(options: SkillOperationOptions | undefined): void {
  if (options?.signal?.aborted) {
    throw new Error("Skill operation cancelled");
  }
}
