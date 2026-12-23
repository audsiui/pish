/** Shared error helpers across the WebUI. */

export function describeError(error: unknown, fallback?: string): string {
  if (error instanceof Error) return error.message;
  if (typeof error === 'string' && error.length > 0) return error;
  return fallback ?? String(error);
}

export function isNotFoundError(error: unknown): boolean {
  return (
    typeof error === 'object' &&
    error !== null &&
    'code' in error &&
    error.code === 'not_found'
  );
}

/** Build a user-facing message such as `保存失败：<reason>`. */
export function prefixedError(prefix: string, error: unknown, fallback?: string): string {
  return `${prefix}：${describeError(error, fallback)}`;
}
