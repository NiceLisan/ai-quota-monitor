export function cloneConfig<T>(cfg: T): T {
  return JSON.parse(JSON.stringify(cfg)) as T;
}

export function isDraftDirty<T>(original: T, draft: T): boolean {
  return JSON.stringify(original) !== JSON.stringify(draft);
}
