export function shownSetting<T extends string>(stored: T | null, resolved: T | undefined): T | null {
  return stored ?? resolved ?? null;
}
