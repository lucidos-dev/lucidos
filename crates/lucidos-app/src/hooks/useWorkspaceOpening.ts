import { useSignal } from '@preact/signals';
import { useEffect, useRef } from 'preact/hooks';
import { abortWarmRemoteWorkspaces } from '../utils/remoteWarmAbort';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from './useDelayedLoading';
import { pageTimeout } from '../store/workspaceRun';

export const NAVIGATION_RELEASE_MS = 15_000;

export function createWorkspaceOpening(onReveal: () => void, onRelease: () => void = () => {}) {
  const controller = new AbortController();
  const { signal } = controller;
  let shownAt: number | null = null;
  const show = pageTimeout(() => {
    shownAt = Date.now();
    onReveal();
  }, SPINNER_DELAY_MS);
  signal.addEventListener('abort', () => clearTimeout(show), { once: true });

  let releaseTimer: ReturnType<typeof setTimeout> | undefined;
  signal.addEventListener('abort', () => clearTimeout(releaseTimer), { once: true });

  function releaseAfterNavigation(ms = NAVIGATION_RELEASE_MS): void {
    if (signal.aborted || releaseTimer !== undefined) return;
    releaseTimer = pageTimeout(() => {
      releaseTimer = undefined;
      if (!signal.aborted) onRelease();
    }, ms);
  }

  async function waitForVisibleFloor(): Promise<void> {
    if (shownAt === null || signal.aborted) return;
    const remaining = LOADER_MIN_VISIBLE_MS - Math.max(0, Date.now() - shownAt);
    if (remaining <= 0) return;
    await new Promise<void>((resolve) => {
      const timer = pageTimeout(finish, remaining);
      function finish() {
        clearTimeout(timer);
        signal.removeEventListener('abort', finish);
        resolve();
      }
      signal.addEventListener('abort', finish, { once: true });
    });
  }

  return { signal, waitForVisibleFloor, releaseAfterNavigation, cancel: () => controller.abort() };
}

export type WorkspaceOpening = ReturnType<typeof createWorkspaceOpening>;

export function useWorkspaceOpening() {
  const state = useSignal<{ route: string; shown: boolean; attempt: WorkspaceOpening } | null>(null);
  const inactive = useRef(false);

  function clear() {
    state.peek()?.attempt.cancel();
    state.value = null;
  }

  function cancel(attempt: WorkspaceOpening | null) {
    if (attempt !== null && state.peek()?.attempt === attempt) clear();
  }

  useEffect(() => {
    inactive.current = false;
    const hide = () => {
      inactive.current = true;
      clear();
      abortWarmRemoteWorkspaces();
    };
    const show = (event: PageTransitionEvent) => {
      if (event.persisted || inactive.current) clear();
      inactive.current = false;
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && state.peek() !== null) clear();
    };
    window.addEventListener('pagehide', hide);
    window.addEventListener('pageshow', show);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('pagehide', hide);
      window.removeEventListener('pageshow', show);
      window.removeEventListener('keydown', onKeyDown);
      hide();
    };
  }, []);

  function blocked() {
    return inactive.current || state.value !== null;
  }

  function begin(route: string): WorkspaceOpening | null {
    if (blocked()) return null;
    const attempt = createWorkspaceOpening(
      () => {
        if (state.peek()?.attempt === attempt) state.value = { route, shown: true, attempt };
      },
      () => cancel(attempt),
    );
    state.value = { route, shown: false, attempt };
    return attempt;
  }

  return { state, blocked, begin, clear, cancel };
}

export type WorkspaceOpenings = ReturnType<typeof useWorkspaceOpening>;
