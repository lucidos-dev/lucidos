import { createBootstrapRequester, type BootstrapRequestOptions } from './bootstrapRequester';
import { showToast } from './store';
import { errorDetail } from '../utils/errorDetail';
import { lazyModule } from '../utils/lazyComponent';

const slices = lazyModule(() => import('./bootstrapSlices'));
let requester: ReturnType<typeof createBootstrapRequester> | undefined;

export const preloadBootstrapHandlers = () => slices.preload();

export async function requestBootstrap(options?: BootstrapRequestOptions): Promise<void> {
  if (!requester) {
    if (!slices.isLoaded() && !await preloadBootstrapHandlers()) throw new Error('Snapshot handlers could not load');
    requester ??= createBootstrapRequester(slices.get().bootstrapSlices());
  }
  return requester.requestBootstrap(options);
}

export function holdGlobalFrame(apply: () => void): void {
  if (requester) requester.holdGlobalFrame(apply);
  else apply();
}

export function reportBootstrapError(error: unknown): void {
  showToast(`Could not refresh the workspace snapshot: ${errorDetail(error)}`, 'error', { key: 'workspace-bootstrap-failed' });
}
