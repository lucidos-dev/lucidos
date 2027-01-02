import { workspaceState } from './workspaceState';
import type { BootstrapRequestOptions, createBootstrapRequester } from './bootstrapRequester';
import { showToast } from './store';
import { errorDetail } from '../utils/errorDetail';
import { lazyModule } from '../utils/lazyComponent';

const slices = lazyModule(() => import('./bootstrapSlices'));
const requester = workspaceState<ReturnType<typeof createBootstrapRequester> | undefined>(() => undefined);

export const preloadBootstrapHandlers = () => slices.preload();

export async function requestBootstrap(options?: BootstrapRequestOptions): Promise<void> {
  if (!requester.current) {
    if (!slices.isLoaded() && !await preloadBootstrapHandlers()) throw new Error('Snapshot handlers could not load');
    requester.current ??= slices.get().createWorkspaceBootstrapRequester();
  }
  return requester.current.requestBootstrap(options);
}

export function holdGlobalFrame(apply: () => void): void {
  if (requester.current) requester.current.holdGlobalFrame(apply);
  else apply();
}

export function reportBootstrapError(error: unknown): void {
  showToast(`Could not refresh the workspace snapshot: ${errorDetail(error)}`, 'error', { key: 'workspace-bootstrap-failed' });
}
