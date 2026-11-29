// Generator-only stub for `@zcode/contracts` (the instruction file lookup goldens). The context adapter imports one
// constant and one date helper at run time; neither affects which instruction files are found. The real package needs a
// build step.
export const CONTEXT_SOURCE_INSTRUCTIONS_READ_FAILED = "user_instructions_read_failed";
export const formatLocalIsoDate = (date: Date): string => date.toISOString().slice(0, 10);

// Names that core `nested-instructions/*` and adapters `fs/text-metadata.ts` pull in at module load. None of them is on
// the path the goldens exercise, except the error class that the file system port of the generator throws.
export const modelMessageContentToText = (): string => "";
export const ReadOutputSchema = {};
export class FileSystemPortError extends Error {
  code = "unknown";
}
export const isFileSystemPortError = (error: unknown): error is FileSystemPortError =>
  error instanceof FileSystemPortError;
export const createFileSystemError = (input: {
  code: string;
  message?: string;
}): FileSystemPortError => {
  const error = new FileSystemPortError(input.message ?? input.code);
  error.code = input.code;
  return error;
};
