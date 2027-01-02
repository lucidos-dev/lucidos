import { WORKSPACE_ID } from '../utils/basePath';
import { pageOwned, pageState } from './workspaceState';

const threadsByLeftWorkspace = pageOwned(new Map<string | null, ReadonlySet<string>>());
const holdsThread = pageState<(threadId: string) => boolean>(() => false);

export function provideHeldThreads(holds: (threadId: string) => boolean): void {
  holdsThread.current = holds;
}

export function rememberLeftThreads(workspaceId: string | null, threadIds: Iterable<string>): void {
  const before = threadsByLeftWorkspace.get(workspaceId) ?? [];
  threadsByLeftWorkspace.set(workspaceId, new Set([...before, ...threadIds]));
}

function threadsNamedBy(url: string, body: unknown): string[] {
  const { pathname, searchParams } = new URL(url, 'http://localhost');
  const named = [/\/threads\/([^/]+)/.exec(pathname)?.[1], searchParams.get('thread_id')];
  if (typeof body === 'string') {
    try {
      named.push((JSON.parse(body) as { thread_id?: string } | null)?.thread_id);
    } catch {
    }
  }
  return named.filter((id): id is string => typeof id === 'string');
}

// INVARIANT: A write never reaches a workspace for a thread that only another workspace of this page holds.
export function namesLeftThread(url: string, body: unknown): boolean {
  if (threadsByLeftWorkspace.size === 0) return false;
  const own = threadsByLeftWorkspace.get(WORKSPACE_ID);
  return threadsNamedBy(url, body).some((id) => {
    if (own?.has(id) || holdsThread.current(id)) return false;
    return [...threadsByLeftWorkspace.values()].some((left) => left.has(id));
  });
}
