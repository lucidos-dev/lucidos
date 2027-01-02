import { signal } from '@preact/signals';
import { h, type ComponentType } from 'preact';
import { showToast } from '../store/store';
import { reloadForStaleChunk } from '../hooks/sw-update';
import { inRun, onRunEnd, pageFetch, pageWait, runSignal, whileRun } from '../store/workspaceRun';
import { HOME_SCOPE_PATH } from './basePath';
import { postClientLog } from './clientLog';
import { CLIENT_BUILD_ID } from 'virtual:build-id';

export type LazyComponent<P> = ComponentType<P> & {
  preload(): Promise<boolean>;
  prefetch(): Promise<boolean>;
  isLoaded(): boolean;
};

export function importedChunkOf(load: () => unknown): string | null {
  return /import\(\s*["'`]([^"'`]+)["'`]\s*\)/.exec(String(load))?.[1] ?? null;
}

// Temporary diagnostic. See docs/temporary-measures.md, Failed lazy-chunk refetch.
export async function probeFailedChunk(file: string): Promise<void> {
  const controlled = typeof navigator !== 'undefined' && !!navigator.serviceWorker?.controller;
  const base = { importedChunk: file, build: CLIENT_BUILD_ID, controlled };
  try {
    const response = await pageFetch(new URL(file, new URL(`${HOME_SCOPE_PATH}assets/`, location.origin)));
    const bytes = (await pageWait(response.arrayBuffer())).byteLength;
    postClientLog('chunk', 'probe', {
      ...base,
      status: response.status,
      type: response.type,
      contentType: response.headers.get('content-type'),
      bytes,
    });
  } catch (err) {
    postClientLog('chunk', 'probe', { ...base, error: String(err).slice(0, 300) });
  }
}

interface ChunkLoader {
  preload(): Promise<boolean>;
  prefetch(): Promise<boolean>;
}

function isCssPreloadError(err: unknown): boolean {
  const message = err instanceof Error ? err.message : String(err);
  return message.includes('Unable to preload CSS');
}

function chunkLoader<T>(load: () => Promise<T>, keep: (value: T) => void, kept: () => boolean): ChunkLoader {
  let loading: Promise<boolean> | null = null;
  let demandedBy: AbortSignal | null = null;
  let cssPreloadFailed: unknown = null;
  const reportOnDemandFailure = (err: unknown): false => {
    const importedChunk = importedChunkOf(load);
    console.error('[lazyComponent] load failed', err);
    postClientLog('chunk', 'load_failed', { message: String(err).slice(0, 300), importedChunk });
    if (!reloadForStaleChunk()) {
      showToast('Failed to load. Refresh the page to try again.', 'error');
      if (importedChunk) void probeFailedChunk(importedChunk);
    }
    return false;
  };
  const run = (onDemand: boolean): Promise<boolean> => {
    if (kept()) return Promise.resolve(true);
    if (cssPreloadFailed !== null) {
      const failed = cssPreloadFailed;
      return onDemand
        ? Promise.resolve().then(() => reportOnDemandFailure(failed))
        : Promise.resolve(false);
    }
    if (onDemand) demandedBy = runSignal();
    if (loading) return loading;
    loading = load().then(
      (value) => {
        loading = null;
        demandedBy = null;
        keep(value);
        return true;
      },
      (err) => {
        const reportFailure = demandedBy !== null && !demandedBy.aborted;
        loading = null;
        demandedBy = null;
        if (isCssPreloadError(err)) cssPreloadFailed = err;
        if (!reportFailure) {
          const importedChunk = importedChunkOf(load);
          console.warn('[lazyComponent] speculative prefetch failed', err);
          postClientLog('chunk', 'prefetch_failed', { message: String(err).slice(0, 300), importedChunk });
          return false;
        }
        return reportOnDemandFailure(err);
      },
    );
    return loading;
  };
  return {
    preload: () => inRun(run(true)),
    prefetch: () => inRun(run(false)),
  };
}

export function lazyComponent<P>(
  loader: () => Promise<ComponentType<P> | { default: ComponentType<P> }>,
  placeholder?: ComponentType<P>,
): LazyComponent<P> {
  const cached = signal<ComponentType<P> | null>(null);
  const { preload, prefetch } = chunkLoader(
    loader,
    (mod) => {
      cached.value = (typeof mod === 'object' && mod !== null && 'default' in mod
        ? mod.default
        : mod) as ComponentType<P>;
    },
    () => cached.peek() !== null,
  );

  function Lazy(props: P) {
    if (!cached.value) {
      void preload();
      return placeholder ? h(placeholder, props as never) : null;
    }
    return h(cached.value, props as never);
  }
  Lazy.displayName = 'Lazy';
  Lazy.preload = preload;
  Lazy.prefetch = prefetch;
  Lazy.isLoaded = () => cached.peek() !== null;
  return Lazy as LazyComponent<P>;
}

export type LazyModule<M> = Pick<LazyComponent<never>, 'preload' | 'prefetch' | 'isLoaded'> & {
  get(): M;
};

export function lazyModule<M>(loader: () => Promise<M>): LazyModule<M> {
  let loaded: M | null = null;
  const { preload, prefetch } = chunkLoader(loader, (mod) => { loaded = mod; }, () => loaded !== null);
  return {
    preload,
    prefetch,
    isLoaded: () => loaded !== null,
    get() {
      if (loaded === null) throw new Error('A lazy module was read before it loaded');
      return loaded;
    },
  };
}

export type ChunkGate = Pick<LazyComponent<never>, 'preload' | 'isLoaded'> & {
  prefetch?(): Promise<boolean>;
};

export function chunkGroup(first: ChunkGate, ...rest: ChunkGate[]): ChunkGate {
  const loadAll = async (mode: 'preload' | 'prefetch') => {
    const run = (part: ChunkGate) => (mode === 'prefetch' && part.prefetch ? part.prefetch() : part.preload());
    return (await run(first)) && (await Promise.all(rest.map(run))).every(Boolean);
  };
  return {
    preload: () => loadAll('preload'),
    prefetch: () => loadAll('prefetch'),
    isLoaded: () => first.isLoaded() && rest.every((part) => part.isLoaded()),
  };
}

export interface PendingOpen {
  readonly pending: boolean;
  cancel(): void;
}

export function whenLoaded(
  lazy: ChunkGate,
  open: () => void,
  trigger: Element | null,
  doc: Document = document,
): PendingOpen {
  if (lazy.isLoaded()) {
    open();
    return { pending: false, cancel() {} };
  }
  const onPress = whileRun((e: PointerEvent) => {
    if (!trigger?.contains(e.target as Node)) handle.cancel();
  });
  const handle = {
    pending: true,
    cancel() {
      handle.pending = false;
      stopOnEnd();
      doc.removeEventListener('pointerdown', onPress, true);
    },
  };
  const stopOnEnd = onRunEnd(() => handle.cancel());
  doc.addEventListener('pointerdown', onPress, true);
  void inRun(lazy.preload()).then((loaded) => {
    if (!handle.pending) return;
    handle.cancel();
    if (loaded) open();
  });
  return handle;
}
