import { CLIENT_BUILD_ID } from 'virtual:build-id';
import { peerClient } from '../../../../packages/lucidos-sdk/src/_peerScope';
import { withHomeBase, HOME_REMOTE_GATEWAY, homeWorkspaceIsBound } from '../utils/basePath';
import { isUnstampedBuildId } from '../utils/buildId';
import { preferences, showToast } from '../store/store';
import { setPreference } from '../api/client';
import { homeStorageKey, markSplashQuiet } from '../utils/workspaceStorage';
import { errorDetail } from '../utils/errorDetail';
import { pageSetup, pageSignal, pageState } from '../store/workspaceState';
import { pageFetch, pageTimeout, pageWait } from '../store/workspaceRun';

export const clientRefreshing = pageSignal(false);


const CLIENT_REFRESH_DISMISSED_KEY = 'client_refresh_dismissed_build';
const ENGINE_SWITCH_DISMISSED_KEY = 'engine_switch_dismissed_build';

function dismissedBuild(key: string): string | undefined {
  return homeWorkspaceIsBound() && preferences.value.status === 'loaded' ? preferences.value.data[key] : undefined;
}

function writeDismissedBuild(key: string, buildId: string): void {
  if (!homeWorkspaceIsBound()) return;
  if (preferences.value.status === 'loaded') {
    preferences.value = {
      status: 'loaded',
      data: { ...preferences.value.data, [key]: buildId },
    };
  }
  setPreference(key, buildId).catch((e) => {
    showToast(`Failed to save ${key} preference: ${errorDetail(e)}`, 'error');
  });
}

const pendingUpdateBuildId = pageState<string | null>(null);

export function noteUpdateBuildId(servedBuildId: string): void {
  pendingUpdateBuildId.current = servedBuildId;
}

export function markSwUpdateDismissed(): void {
  if (pendingUpdateBuildId.current === null) return;
  writeDismissedBuild(CLIENT_REFRESH_DISMISSED_KEY, pendingUpdateBuildId.current);
}

export function wasSwUpdateDismissed(servedBuildId: string): boolean {
  return dismissedBuild(CLIENT_REFRESH_DISMISSED_KEY) === servedBuildId;
}

const announcedEngineVersionId = pageState<string | null>(null);

export function noteAnnouncedEngineVersion(versionId: string): void {
  announcedEngineVersionId.current = versionId;
}

export function markEngineVersionDismissed(): void {
  if (announcedEngineVersionId.current === null) return;
  writeDismissedBuild(ENGINE_SWITCH_DISMISSED_KEY, announcedEngineVersionId.current);
}

export function dismissedEngineVersion(): string | undefined {
  return dismissedBuild(ENGINE_SWITCH_DISMISSED_KEY);
}

export function wasEngineVersionDismissed(versionId: string): boolean {
  return dismissedEngineVersion() === versionId;
}

const announcedBuildFailureId = pageState<string | null>(null);
const dismissedBuildFailureId = pageState<string | null>(null);

export function noteAnnouncedBuildFailure(failureId: string): void {
  announcedBuildFailureId.current = failureId;
}

export function markBuildFailureDismissed(): void {
  dismissedBuildFailureId.current = announcedBuildFailureId.current;
}

export function wasBuildFailureDismissed(failureId: string): boolean {
  return dismissedBuildFailureId.current === failureId;
}

const REFRESH_SWAP_TIMEOUT_MS = 4000;

const REFRESH_DEADLINE_MS = 15_000;

const BUST_BOUND_MS = 2000;

export const SHELL_CACHE_PREFIX = 'lucidos-shell-';

export async function bustShellCaches(): Promise<void> {
  if (typeof caches === 'undefined') return;
  try {
    const names = await caches.keys();
    await Promise.all(
      names.filter((n) => n.startsWith(SHELL_CACHE_PREFIX)).map((n) => caches.delete(n)),
    );
  } catch {
  }
}

export function isRunningServedBuild(servedBuildId: string | null): boolean {
  return servedBuildId !== null
    && !isUnstampedBuildId(CLIENT_BUILD_ID)
    && servedBuildId === CLIENT_BUILD_ID;
}

export function refreshClient(opts: { evictAssets?: boolean } = {}): void {
  clientRefreshing.value = true;
  markSplashQuiet();
  if (HOME_REMOTE_GATEWAY !== null || typeof navigator === 'undefined' || !('serviceWorker' in navigator)) {
    window.location.reload();
    return;
  }
  let reloaded = false;
  let swapTimer: ReturnType<typeof setTimeout> | null = null;
  const reloadOnce = (): void => {
    if (reloaded) return;
    reloaded = true;
    if (swapTimer !== null) clearTimeout(swapTimer);
    clearTimeout(deadlineTimer);
    window.location.reload();
  };
  const bustThenReload = (): void => {
    pageTimeout(reloadOnce, BUST_BOUND_MS);
    void bustShellCaches().finally(reloadOnce);
  };
  const deadlineTimer = pageTimeout(bustThenReload, REFRESH_DEADLINE_MS);
  navigator.serviceWorker.addEventListener('controllerchange', reloadOnce, { once: true });
  getServedBuildId()
    .then(async (served) => {
      if (isRunningServedBuild(served)) {
        if (opts.evictAssets) bustThenReload();
        else reloadOnce();
        return;
      }
      const reg = await navigator.serviceWorker.getRegistration();
      if (!reg) { reloadOnce(); return; }
      await reg.update().catch(() => {  });
      if (reg.installing || reg.waiting) {
        swapTimer = pageTimeout(() => {
          swapTimer = null;
          bustThenReload();
        }, REFRESH_SWAP_TIMEOUT_MS);
      } else {
        bustThenReload();
      }
    })
    .catch(reloadOnce);
}

const CHUNK_RELOAD_WINDOW_MS = 30_000;
const CHUNK_RELOAD_KEY = 'lucidos-chunk-reload-at';

export function shouldReloadForStaleChunk(now: number): boolean {
  try {
    const last = Number(sessionStorage.getItem(homeStorageKey(CHUNK_RELOAD_KEY)) || '0');
    if (now - last < CHUNK_RELOAD_WINDOW_MS) return false;
    sessionStorage.setItem(homeStorageKey(CHUNK_RELOAD_KEY), String(now));
    return true;
  } catch {
    return false;
  }
}

const staleChunkReloadStarted = pageState(false);

export const NAVIGATION_CANCEL_WINDOW_MS = 2000;
const leavingAt = pageState<number | null>(null);
pageSetup(() => {
  if (typeof window !== 'undefined') {
    const markLeaving = () => {
      leavingAt.current = Date.now();
    };
    window.addEventListener('beforeunload', markLeaving);
    window.addEventListener('pagehide', markLeaving);
    window.addEventListener('pageshow', () => {
      leavingAt.current = null;
    });
  }
});

function pageIsLeaving(now: number): boolean {
  return leavingAt.current !== null && now - leavingAt.current < NAVIGATION_CANCEL_WINDOW_MS;
}

export function reloadForStaleChunk(): boolean {
  const now = Date.now();
  if (pageIsLeaving(now)) return true;
  if (staleChunkReloadStarted.current) return true;
  if (!shouldReloadForStaleChunk(now)) return false;
  staleChunkReloadStarted.current = true;
  refreshClient({ evictAssets: true });
  return true;
}

const SHELL_BUILD_ID_RE = /<meta\s+name="lucidos-build-id"\s+content="([^"]+)"\s*\/?>/;
const PEER_FALLBACK_RE = /<meta\s+name="lucidos-peer-client-unavailable"\s/;
const SHELL_BUILD_ID_SCAN_BYTES = 8 * 1024;

async function readShellBuildId(response: Response): Promise<string | null> {
  const runningPeerClient = peerClient() !== null;
  const inspect = (prefix: string): string | null | undefined => runningPeerClient && PEER_FALLBACK_RE.test(prefix)
    ? null
    : SHELL_BUILD_ID_RE.exec(prefix)?.[1];
  if (!response.body) {
    return inspect((await pageWait(response.text())).slice(0, SHELL_BUILD_ID_SCAN_BYTES)) ?? null;
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let remaining = SHELL_BUILD_ID_SCAN_BYTES;
  let prefix = '';
  try {
    while (remaining > 0) {
      const { done, value } = await reader.read();
      if (done) return null;
      const chunk = value.subarray(0, remaining);
      remaining -= chunk.byteLength;
      prefix += decoder.decode(chunk, { stream: true });
      const id = inspect(prefix);
      if (id !== undefined) return id;
    }
    return null;
  } finally {
    void reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export async function getServedBuildId(): Promise<string | null> {
  try {
    const response = await pageFetch(withHomeBase('/'), { cache: 'no-store', headers: { Accept: 'text/html' } });
    if (!response.ok || response.headers.has('x-lucidos-pairing')) return null;
    const id = await readShellBuildId(response);
    return id && !isUnstampedBuildId(id) ? id : null;
  } catch {
    return null;
  }
}

export function requestServiceWorkerBuildId(): void {
  if (typeof navigator === 'undefined' || !('serviceWorker' in navigator)) return;
  const sw = navigator.serviceWorker;
  if (sw.controller) {
    sw.controller.postMessage({ type: 'lucidos:get-build-id' });
    return;
  }
  sw.ready
    .then((reg) => reg.active?.postMessage({ type: 'lucidos:get-build-id' }))
    .catch(() => {  });
}
