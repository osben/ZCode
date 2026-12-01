export function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object";
}

export function stringProperty(record: Record<string, unknown>, key: string): string | undefined {
  const value = record[key];
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

export function numberProperty(
  record: Record<string, unknown> | undefined,
  key: string,
): number | undefined {
  const value = record?.[key];
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

export function stringMetadata(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

// Copy-on-write walk over plain objects and arrays: untouched subtrees keep their identity.
export function wellFormed<T>(
  value: T,
  counter: { replacedStrings: number },
  ancestors = new Set<object>()): T {
  if (typeof value === "string") {
    if (value.isWellFormed()) return value;
    counter.replacedStrings += 1;
    return value.toWellFormed() as T;
  }
  if (!isPlainContainer(value) || ancestors.has(value)) return value;
  ancestors.add(value);
  let copy: Record<string, unknown> | unknown[] | undefined;
  const source = value as Record<string, unknown>;
  for (const key of Object.keys(source)) {
    const next = wellFormed(source[key], counter, ancestors);
    if (next === source[key]) continue;
    copy ??= Array.isArray(value) ? value.slice() : { ...source };
    (copy as Record<string, unknown>)[key] = next;
  }
  ancestors.delete(value);
  return (copy ?? value) as T;
}

function isPlainContainer(value: unknown): value is object {
  if (Array.isArray(value)) return true;
  if (value === null || typeof value !== "object") return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}
