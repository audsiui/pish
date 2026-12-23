/** Prepend an older history page without duplicating ids already in view. */
export function mergeOlderMessages<T extends { id: string }>(
  existing: T[],
  older: T[],
): T[] {
  const seen = new Set(existing.map((item) => item.id));
  return [...older.filter((item) => !seen.has(item.id)), ...existing];
}

/** Append a newer page while skipping ids that are already present. */
export function mergeNewerItems<T extends { id: string }>(
  existing: T[],
  incoming: T[],
): T[] {
  const seen = new Set(existing.map((item) => item.id));
  return [...existing, ...incoming.filter((item) => !seen.has(item.id))];
}
