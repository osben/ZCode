// Generator-only stub for `@zcode/contracts` (the memory write boundary goldens). `tool/path-policy.ts` imports the two
// error helpers only to throw for an empty or relative base path. The generator never passes such input, so the stub only
// has to resolve; the real package needs a build step.
export const CoreErrorType = {
  ToolExecutionFailed: "tool_execution_failed",
  ConfigurationError: "configuration_error",
} as const;
export const createCoreError = (_type: string, message: string): Error => new Error(message);
