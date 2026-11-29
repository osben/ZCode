// Generator-only stub for `@zcode/contracts` (the instruction file lookup goldens). The context adapter imports one
// constant and one date helper at run time; neither affects which instruction files are found. The real package needs a
// build step.
export const CONTEXT_SOURCE_INSTRUCTIONS_READ_FAILED = "user_instructions_read_failed";
export const formatLocalIsoDate = (date: Date): string => date.toISOString().slice(0, 10);
