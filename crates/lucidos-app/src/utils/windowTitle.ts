
import { isTauri } from './platform';
import { setWindowTitle } from './tauri';
import { pageState } from '../store/workspaceState';
import { inRun, runSignal } from '../store/workspaceRun';

const PRODUCT = 'Lucidos';

function qualifiedWorkspace(workspace: string, remoteGateway?: string | null): string {
  const name = workspace.trim();
  if (!name) return '';
  const gateway = remoteGateway?.trim();
  return gateway ? `${name} @${gateway}` : name;
}

export function documentTitle(
  workspace: string,
  unread: number,
  remoteGateway?: string | null,
): string {
  const name = qualifiedWorkspace(workspace, remoteGateway);
  const base = name ? `${PRODUCT} - ${name}` : PRODUCT;
  return unread > 0 ? `(${unread}) ${base}` : base;
}

export function nativeWindowTitle(workspace: string, remoteGateway?: string | null): string {
  return qualifiedWorkspace(workspace, remoteGateway) || PRODUCT;
}

const applied = pageState('');
const queue = pageState<Promise<void>>(Promise.resolve());

export function resetWindowTitlePush(): void {
  applied.current = '';
  queue.current = Promise.resolve();
}

export function pushNativeWindowTitle(
  workspace: string,
  remoteGateway?: string | null,
): Promise<void> {
  if (!isTauri()) return Promise.resolve();
  const title = nativeWindowTitle(workspace, remoteGateway);
  const signal = runSignal();
  queue.current = queue.current.then(() => {
    if (signal.aborted || title === applied.current) return;
    return setWindowTitle(title).then(
      () => {
        applied.current = title;
      },
      (e: unknown) => console.warn('[window] title not applied', e),
    );
  });
  return inRun(queue.current);
}
