// @ts-expect-error — Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error — same
import { dirname, resolve } from 'node:path';
// @ts-expect-error — same
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  withPreloadedCallerDevice,
  withPreloadedHealth,
  withPreloadedPairingSession,
  type WorkspacePreloadHandle,
} from './workspacePreload';

const here = dirname(fileURLToPath(import.meta.url));
const indexHtml: string = readFileSync(resolve(here, '../../index.html'), 'utf8');
const mainTsx: string = readFileSync(resolve(here, '../main.tsx'), 'utf8');
const startupTs: string = readFileSync(resolve(here, '../store/startup.ts'), 'utf8');

function extractPreloadScript(): string {
  const block = indexHtml
    .split('<script>')
    .find((chunk) => chunk.includes('window.__lucidosWorkspacePreload'))
    ?.split('</script>')[0];
  if (!block) throw new Error('workspace preload <script> not found in index.html');
  return block;
}

function runHeadPreload(opts: {
  base?: string | null;
  pairingMeta?: boolean;
  pairingLaunch?: boolean;
  workspaceResume?: boolean;
  historyBounce?: boolean;
} = {}) {
  const source = extractPreloadScript();
  const fetched: Array<{ url: string; init?: RequestInit }> = [];
  const fakeWindow: Record<string, unknown> = {
    lucidosPairingLaunch: opts.pairingLaunch ?? false,
    lucidosWorkspaceResume: opts.workspaceResume ?? false,
    lucidosHistoryBounce: opts.historyBounce ?? false,
  };
  const fakeDocument = {
    querySelector: (selector: string) => {
      if (selector === 'base') {
        return opts.base == null ? null : { getAttribute: () => opts.base };
      }
      if (selector === 'meta[name="lucidos-pairing"]') {
        return opts.pairingMeta ? {} : null;
      }
      return null;
    },
  };
  const fakeFetch = vi.fn((url: string, init?: RequestInit) => {
    fetched.push({ url, init });
    return Promise.resolve(new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    }));
  });

  new Function('window', 'document', 'fetch', 'AbortController', 'performance', source)(
    fakeWindow,
    fakeDocument,
    fakeFetch,
    AbortController,
    performance,
  );

  return {
    fetched,
    handle: fakeWindow.__lucidosWorkspacePreload as WorkspacePreloadHandle | undefined,
  };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

describe('index.html <head> workspace preload IIFE', () => {
  it('preloads health and pairingSession (not callerDevice) on a local workspace', () => {
    const { fetched, handle } = runHeadPreload({ base: '/dev/' });
    expect(handle?.api).toBe('/dev/api/v1');
    expect(handle?.health).not.toBeNull();
    expect(handle?.pairingSession).not.toBeNull();
    expect(handle?.callerDevice).toBeNull();
    expect(fetched.map((f) => f.url)).toEqual([
      '/dev/api/v1/health',
      '/~/api/v1/auth/session',
    ]);
    for (const call of fetched) {
      expect(call.init?.credentials).toBe('same-origin');
      expect(call.url).not.toContain('/bootstrap');
      expect(call.url).not.toContain('/threads');
    }
  });

  it('preloads health, pairingSession, and callerDevice on a remote workspace', () => {
    const { fetched, handle } = runHeadPreload({ base: '/dev@mac-mini/' });
    expect(handle?.api).toBe('/dev@mac-mini/api/v1');
    expect(handle?.health).not.toBeNull();
    expect(handle?.pairingSession).not.toBeNull();
    expect(handle?.callerDevice).not.toBeNull();
    expect(fetched.map((f) => f.url)).toEqual([
      '/dev@mac-mini/api/v1/health',
      '/~/api/v1/auth/session',
      '/dev@mac-mini/api/v1/devices/caller',
    ]);
  });

  it('preloads root /api/v1/health and pairingSession on direct-engine loads', () => {
    for (const base of [null, '/', 'https://localhost:3000/']) {
      const { fetched, handle } = runHeadPreload({ base });
      expect(handle?.api, String(base)).toBe('/api/v1');
      expect(handle?.callerDevice, String(base)).toBeNull();
      expect(fetched.map((f) => f.url), String(base)).toEqual([
        '/api/v1/health',
        '/~/api/v1/auth/session',
      ]);
    }
  });

  it('skips preloading on picker, pairing, resume, and history-bounce loads', () => {
    const skipCases = [
      { name: 'picker', opts: { base: '/~/' } },
      { name: 'pairing meta', opts: { base: '/dev/', pairingMeta: true } },
      { name: 'pairing launch', opts: { base: '/dev/', pairingLaunch: true } },
      { name: 'workspace resume', opts: { base: '/dev/', workspaceResume: true } },
      { name: 'history bounce', opts: { base: '/dev/', historyBounce: true } },
    ];
    for (const { name, opts } of skipCases) {
      const { fetched, handle } = runHeadPreload(opts);
      expect(handle, name).toBeUndefined();
      expect(fetched, name).toEqual([]);
    }
  });
});

describe('workspacePreload slot consumers', () => {
  beforeEach(() => {
    delete window.__lucidosWorkspacePreload;
  });

  afterEach(() => {
    delete window.__lucidosWorkspacePreload;
    vi.useRealTimers();
  });

  it('consumes each slot once and deletes the handle when all slots are drained', async () => {
    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: {
        promise: Promise.resolve(jsonResponse({
          status: 'ok',
          workspace: 'dev',
          workspace_path: '/tmp/dev',
          started_at: '2026-12-20T00:00:00Z',
        })),
      },
      pairingSession: {
        promise: Promise.resolve(jsonResponse({
          paired: true,
          local: true,
          device_id: 'dev-1',
        })),
      },
      callerDevice: {
        promise: Promise.resolve(jsonResponse({ device_id: 'peer:dev-1' })),
      },
      startedAt: 0,
    };

    const healthFallback = vi.fn().mockResolvedValue({
      status: 'ok',
      workspace: 'fallback',
      workspace_path: '/tmp/fb',
      started_at: '2026-12-20T00:00:00Z',
    });
    const health = await withPreloadedHealth(healthFallback);
    expect(health.workspace).toBe('dev');
    expect(healthFallback).not.toHaveBeenCalled();
    expect((await withPreloadedHealth(healthFallback)).workspace).toBe('fallback');
    expect(healthFallback).toHaveBeenCalledTimes(1);
    expect(window.__lucidosWorkspacePreload).toBeDefined();

    const sessionFallback = vi.fn().mockResolvedValue({ paired: true, local: true, device_id: 'fb-session' });
    const session = await withPreloadedPairingSession(sessionFallback);
    expect(session.device_id).toBe('dev-1');
    expect(sessionFallback).not.toHaveBeenCalled();
    expect((await withPreloadedPairingSession(sessionFallback)).device_id).toBe('fb-session');
    expect(window.__lucidosWorkspacePreload).toBeDefined();

    const callerFallback = vi.fn().mockResolvedValue({ device_id: 'peer:fb' });
    const caller = await withPreloadedCallerDevice(callerFallback);
    expect(caller.device_id).toBe('peer:dev-1');
    expect(callerFallback).not.toHaveBeenCalled();
    expect((await withPreloadedCallerDevice(callerFallback)).device_id).toBe('peer:fb');
    expect(window.__lucidosWorkspacePreload).toBeUndefined();
  });

  it('falls back immediately on stopped workspace (503), non-JSON, redirected, or rejected preloads', async () => {
    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: {
        promise: Promise.resolve(jsonResponse({ error: 'Workspace is stopped', stopped: true }, 503)),
      },
      pairingSession: {
        promise: Promise.resolve(new Response('<html>login</html>', {
          status: 200,
          headers: { 'content-type': 'text/html' },
        })),
      },
      callerDevice: {
        promise: Promise.resolve(null),
      },
      startedAt: 0,
    };

    const healthFb = vi.fn().mockResolvedValue({
      status: 'ok',
      workspace: 'fb',
      workspace_path: '/tmp/fb',
      started_at: '2026-12-20T00:00:00Z',
    });
    const sessionFb = vi.fn().mockResolvedValue({ paired: true, local: true, device_id: 'fb-dev' });
    const callerFb = vi.fn().mockResolvedValue({ device_id: 'peer:fb' });

    expect((await withPreloadedHealth(healthFb)).workspace).toBe('fb');
    expect((await withPreloadedPairingSession(sessionFb)).device_id).toBe('fb-dev');
    expect((await withPreloadedCallerDevice(callerFb)).device_id).toBe('peer:fb');
  });

  it('hedges stalled headers without aborting the preload early, and aborts preload once fallback wins', async () => {
    vi.useFakeTimers();
    const abort = vi.fn();
    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: {
        promise: new Promise<Response | null>(() => {}),
        abort,
      },
      pairingSession: null,
      callerDevice: null,
      startedAt: 0,
    };

    const fallback = vi.fn().mockResolvedValue({
      status: 'ok',
      workspace: 'fallback-dev',
      workspace_path: '/tmp/fb',
      started_at: '2026-12-20T00:00:00Z',
    });
    const pending = withPreloadedHealth(fallback, { timeoutMs: 250 });
    await vi.advanceTimersByTimeAsync(250);
    expect((await pending).workspace).toBe('fallback-dev');
    expect(fallback).toHaveBeenCalledTimes(1);
    expect(abort).toHaveBeenCalledTimes(1);
  });

  it('hedges a stalled JSON body read and aborts the slot when fallback resolves', async () => {
    vi.useFakeTimers();
    const abort = vi.fn();
    const stalledRes = {
      ok: true,
      redirected: false,
      headers: new Headers({ 'content-type': 'application/json' }),
      json: () => new Promise(() => {}),
    } as unknown as Response;

    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: null,
      pairingSession: {
        promise: Promise.resolve(stalledRes),
        abort,
      },
      callerDevice: null,
      startedAt: 0,
    };

    const fallback = vi.fn().mockResolvedValue({ paired: true, local: true, device_id: 'fb-session' });
    const pending = withPreloadedPairingSession(fallback, { timeoutMs: 200 });
    await vi.advanceTimersByTimeAsync(200);
    expect((await pending).device_id).toBe('fb-session');
    expect(fallback).toHaveBeenCalledTimes(1);
    expect(abort).toHaveBeenCalledTimes(1);
  });

  it('keeps a slow healthy preload eligible past the hedge delay and aborts the fallback if preload wins', async () => {
    vi.useFakeTimers();
    const preloadAbort = vi.fn();
    let resolvePreload!: (res: Response) => void;
    let fallbackSignal: AbortSignal | undefined;

    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: null,
      pairingSession: null,
      callerDevice: {
        promise: new Promise<Response | null>((resolve) => { resolvePreload = resolve; }),
        abort: preloadAbort,
      },
      startedAt: 0,
    };

    const fallback = vi.fn((signal?: AbortSignal) => {
      fallbackSignal = signal;
      return new Promise<{ device_id: string | null }>((_, reject) => {
        signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
      });
    });

    const controller = new AbortController();
    const pending = withPreloadedCallerDevice(fallback, { signal: controller.signal, timeoutMs: 1500 });

    await vi.advanceTimersByTimeAsync(1500);
    expect(fallback).toHaveBeenCalledTimes(1);
    expect(preloadAbort).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1500);
    resolvePreload(jsonResponse({ device_id: 'peer:slow-healthy' }));
    expect(await pending).toEqual({ device_id: 'peer:slow-healthy' });
    expect(preloadAbort).not.toHaveBeenCalled();
    expect(fallbackSignal?.aborted).toBe(true);
  });

  it('aborts immediately when the caller AbortSignal fires', async () => {
    const abort = vi.fn();
    const controller = new AbortController();
    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: null,
      pairingSession: null,
      callerDevice: {
        promise: new Promise<Response | null>(() => {}),
        abort,
      },
      startedAt: 0,
    };

    const fallback = vi.fn();
    const pending = withPreloadedCallerDevice(fallback, { signal: controller.signal, timeoutMs: 5000 });
    controller.abort(new DOMException('Timed out', 'TimeoutError'));
    await expect(pending).rejects.toThrow();
    expect(abort).toHaveBeenCalledTimes(1);
    expect(fallback).not.toHaveBeenCalled();
  });
});

describe('Phase 3 end-to-end preload consumption and fallback', () => {
  const originalFetch = globalThis.fetch;

  beforeEach(() => {
    delete window.__lucidosWorkspacePreload;
    localStorage.clear();
  });

  afterEach(() => {
    delete window.__lucidosWorkspacePreload;
    localStorage.clear();
    globalThis.fetch = originalFetch;
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('checkHealth consumes preloaded health with zero extra fetches and falls back on 503 stopped workspace', async () => {
    const fetchMock = vi.fn();
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: {
        promise: Promise.resolve(jsonResponse({
          status: 'ok',
          workspace: 'dev',
          workspace_path: '/tmp/dev',
          started_at: '2026-12-20T00:00:00Z',
        })),
      },
      pairingSession: null,
      callerDevice: null,
      startedAt: 0,
    };

    const { checkHealth } = await import('../api/client/chat');
    const first = await checkHealth();
    expect(first.status).toBe('loaded');
    expect(fetchMock).not.toHaveBeenCalled();

    const stoppedResponse = () => new Response(JSON.stringify({ error: 'Workspace is stopped' }), {
      status: 503,
      headers: {
        'content-type': 'application/json',
        'x-lucidos-workspace-state': 'stopped',
      },
    });
    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: { promise: Promise.resolve(stoppedResponse()) },
      pairingSession: null,
      callerDevice: null,
      startedAt: 0,
    };
    fetchMock.mockResolvedValueOnce(stoppedResponse());

    const second = await checkHealth();
    expect(second).toEqual({ status: 'stopped' });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('adoptRoutedDeviceId consumes preloaded session and falls back within deadline when preload stalls', async () => {
    const fetchMock = vi.fn();
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: null,
      pairingSession: {
        promise: Promise.resolve(jsonResponse({
          paired: true,
          local: true,
          device_id: 'preloaded-gw-id',
        })),
      },
      callerDevice: null,
      startedAt: 0,
    };

    const { adoptRoutedDeviceId } = await import('../store/actions/devices');
    expect(await adoptRoutedDeviceId({ workspace: 'dev', relayed: false })).toBe(true);
    expect(localStorage.getItem('lucidos-device-id')).toBe('preloaded-gw-id');
    expect(fetchMock).not.toHaveBeenCalled();

    vi.useFakeTimers();
    localStorage.clear();
    const abort = vi.fn();
    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: null,
      pairingSession: {
        promise: new Promise<Response | null>(() => {}),
        abort,
      },
      callerDevice: null,
      startedAt: 0,
    };
    fetchMock.mockResolvedValueOnce(jsonResponse({
      paired: true,
      local: true,
      device_id: 'fallback-gw-id',
    }));

    const adoption = adoptRoutedDeviceId({ workspace: 'dev', relayed: false });
    await vi.advanceTimersByTimeAsync(1500);
    expect(await adoption).toBe(true);
    expect(abort).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem('lucidos-device-id')).toBe('fallback-gw-id');
  });

  it('adoptRelayedDeviceId succeeds when a 3s /devices/caller preload finishes within the 4s budget', async () => {
    vi.useFakeTimers();
    const preloadAbort = vi.fn();
    let resolvePreload!: (res: Response) => void;
    let fallbackAborted = false;

    const fetchMock = vi.fn((_url: string, init?: RequestInit) => new Promise<Response>((resolve, reject) => {
      const timer = setTimeout(() => resolve(jsonResponse({ device_id: 'peer:fallback-id' })), 3000);
      init?.signal?.addEventListener('abort', () => {
        fallbackAborted = true;
        clearTimeout(timer);
        reject(new DOMException('Aborted', 'AbortError'));
      }, { once: true });
    }));
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    window.__lucidosWorkspacePreload = {
      api: '/api/v1',
      health: null,
      pairingSession: null,
      callerDevice: {
        promise: new Promise<Response | null>((resolve) => { resolvePreload = resolve; }),
        abort: preloadAbort,
      },
      startedAt: 0,
    };

    localStorage.setItem('lucidos-relayed-device-id', 'peer:slow-3s-id');
    const { adoptRelayedDeviceId } = await import('../store/actions/devices');
    const { getRelayedDeviceId, setRelayedDeviceId } = await import('./deviceIdHeader');
    setRelayedDeviceId(null);

    const adoption = adoptRelayedDeviceId(null);
    await vi.advanceTimersByTimeAsync(1500);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(preloadAbort).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(1500);
    resolvePreload(jsonResponse({ device_id: 'peer:slow-3s-id' }));
    expect(await adoption).toBe(true);
    expect(preloadAbort).not.toHaveBeenCalled();
    expect(fallbackAborted).toBe(true);
    expect(getRelayedDeviceId()).toBe('peer:slow-3s-id');
  });
});

describe('Phase 3 startup wiring invariants', () => {
  it('preloads bootstrapSlices eagerly alongside App.preload and awaits it before render (ADR 0912)', () => {
    const preloadIdx = mainTsx.indexOf('void App.preload();');
    const bootstrapEagerIdx = mainTsx.indexOf('void preloadBootstrapHandlers();');
    const awaitBootstrapIdx = mainTsx.indexOf('await preloadBootstrapHandlers();');
    const renderIdx = mainTsx.indexOf('render(');
    expect(preloadIdx).toBeGreaterThan(-1);
    expect(bootstrapEagerIdx).toBeGreaterThan(preloadIdx);
    expect(awaitBootstrapIdx).toBeGreaterThan(bootstrapEagerIdx);
    expect(renderIdx).toBeGreaterThan(awaitBootstrapIdx);
  });

  it('starts connectThreadEvents immediately alongside checkConnection in startClient', () => {
    expect(startupTs).toMatch(/connectThreadEvents\(\);\s*checkConnection\(\)\.then/);
  });
});
