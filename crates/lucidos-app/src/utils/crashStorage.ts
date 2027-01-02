/** Temporary diagnostics: docs/temporary-measures.md § Page health log. */
import { HOME_BASE_PATH } from './basePath';
import { pageState } from '../store/workspaceState';
import { homeStorageKey } from './workspaceStorage';

export const crashStorageKey = (workspace: string) => `lucidos-crash:${workspace}`;

const priorRecord = pageState<{ raw: string | null } | undefined>(undefined);

export function preserveCrashRecord(): void {
  if (priorRecord.current) return;
  priorRecord.current = { raw: null };
  try {
    const key = homeStorageKey(crashStorageKey(HOME_BASE_PATH));
    const raw = localStorage.getItem(key);
    localStorage.removeItem(key);
    priorRecord.current.raw = raw && raw.length <= 2300 ? raw : null;
  } catch {  }
}

export function takeCrashRecord(): string | null {
  preserveCrashRecord();
  const raw = priorRecord.current!.raw;
  priorRecord.current!.raw = null;
  return raw;
}
