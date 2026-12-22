import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
// @ts-expect-error Node APIs available at runtime via Vitest
import { readFileSync } from 'node:fs';
// @ts-expect-error same
import { dirname, resolve } from 'node:path';
// @ts-expect-error same
import { fileURLToPath } from 'node:url';
import {
  consumePreloadedThreadEvents,
  consumePreloadedThreadSummary,
  extractPreloadThreadId,
} from './deepLinkPreload';
import {
  consumeProvisionalReads,
  installRestoreAdmission,
} from './restoreAdmission';
import { _resetBootTimingForTesting } from './bootTiming';
import { THREAD_EVENTS_PAGE_SIZE } from '../store/actions/thread-loading';

const here: string = dirname(fileURLToPath(import.meta.url));
const indexHtml = readFileSync(resolve(here, '../../index.html'), 'utf-8');
const TID = '9eb68e15-1111-4222-8333-444455556666';
const NAV_TAP = encodeURIComponent(JSON.stringify({ kind: 'navigate', to: { target: 'thread', id: TID } }));

function jsonResponse(body: unknown, init?: { status?: number; redirected?: boolean; contentType?: string }): Response {
  const status = init?.status ?? 200;
  const contentType = init?.contentType ?? 'application/json; charset=utf-8';
  const res = new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': contentType },
  });
  if (init?.redirected) {
    Object.defineProperty(res, 'redirected', { value: true });
  }
  return res;
}

beforeEach(() => {
  vi.stubGlobal('window', {} as Window);
  installRestoreAdmission({
    wait: () => Promise.resolve(),
    ready: () => false,
    phase: () => 'awaiting-hello',
    provisional: () => true,
  });
  _resetBootTimingForTesting();
  consumeProvisionalReads();
});

afterEach(() => {
  vi.unstubAllGlobals();
  installRestoreAdmission({ wait: () => Promise.resolve(), ready: () => true, phase: () => 'admitted', provisional: () => false });
  consumeProvisionalReads();
});

describe('extractPreloadThreadId', () => {
  it('extracts a valid UUID from a navigate-to-thread tap in query params', () => {
    expect(extractPreloadThreadId(`?notification=n1&thread=${TID}&tap=${NAV_TAP}`, '')).toBe(TID);
  });

  it('uses the destination thread_id when a thread tap does not include id', () => {
    const tap = encodeURIComponent(JSON.stringify({ kind: 'navigate', to: { target: 'thread', thread_id: TID } }));
    expect(extractPreloadThreadId(`?notification=n1&tap=${tap}`, '')).toBe(TID);
  });

  it('extracts a valid UUID from notification hash params (hash wins over query)', () => {
    expect(extractPreloadThreadId('?notification=n1&tap=bad', `#notification=n2&tap=${NAV_TAP}`)).toBe(TID);
    expect(extractPreloadThreadId(`?notification=n1&tap=${NAV_TAP}`, '#notification=')).toBeNull();
  });

  it('extracts a valid UUID from bare #thread=<uuid> cross-workspace hash', () => {
    expect(extractPreloadThreadId('', `#thread=${TID}`)).toBe(TID);
  });

  it('does not preload for a default modal notification that only carries thread= without a navigate tap', () => {
    expect(extractPreloadThreadId(`?notification=n1&thread=${TID}&event=e1`, '')).toBeNull();
  });

  it('rejects non-UUID thread values and non-notification URLs', () => {
    const badTap = encodeURIComponent(JSON.stringify({ kind: 'navigate', to: { target: 'thread', id: '../../etc/passwd' } }));
    expect(extractPreloadThreadId(`?notification=n1&tap=${badTap}`, '')).toBeNull();
    expect(extractPreloadThreadId(`?thread=${TID}`, '')).toBeNull();
    expect(extractPreloadThreadId('', '#notifications')).toBeNull();
    expect(extractPreloadThreadId('', '#app=my-app')).toBeNull();
  });
});

describe('index.html inline preload pin', () => {
  it('uses THREAD_EVENTS_PAGE_SIZE for the preloaded events limit', () => {
    expect(indexHtml).toContain(`/events?limit=${THREAD_EVENTS_PAGE_SIZE}`);
  });
});

describe('deepLinkPreload consumers', () => {
  it('consumes summary and events once, then deletes the handle', async () => {
    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(jsonResponse({ thread_id: TID, title: 'Hello' })),
      events: Promise.resolve(jsonResponse({ events: [], maxSequence: 12 })),
      startedAt: 10,
    };

    const summary = await consumePreloadedThreadSummary(TID);
    expect(summary).toMatchObject({ thread_id: TID, title: 'Hello' });
    expect(consumePreloadedThreadSummary(TID)).toBeNull();
    expect(window.__lucidosDeepLinkPreload).toBeDefined();

    const events = await consumePreloadedThreadEvents(TID);
    expect(events).toMatchObject({ events: [], maxSequence: 12 });
    expect(consumePreloadedThreadEvents(TID)).toBeNull();
    expect(window.__lucidosDeepLinkPreload).toBeUndefined();
  });

  it('ignores a handle for a different thread id', () => {
    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(jsonResponse({ thread_id: TID })),
      events: Promise.resolve(jsonResponse({ events: [] })),
      startedAt: 10,
    };
    expect(consumePreloadedThreadSummary('aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee')).toBeNull();
    expect(consumePreloadedThreadEvents('aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee')).toBeNull();
  });

  it('returns null on non-OK, redirected, HTML, or rejected responses so callers fall back cleanly', async () => {
    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(jsonResponse({ error: 'booting' }, { status: 503 })),
      events: Promise.resolve(jsonResponse({ events: [] }, { redirected: true })),
      startedAt: 10,
    };
    expect(await consumePreloadedThreadSummary(TID)).toBeNull();
    expect(await consumePreloadedThreadEvents(TID)).toBeNull();

    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(new Response('<html>boot splash</html>', {
        status: 200,
        headers: { 'content-type': 'text/html' },
      })),
      events: Promise.reject(new TypeError('network down')),
      startedAt: 10,
    };
    expect(await consumePreloadedThreadSummary(TID)).toBeNull();
    expect(await consumePreloadedThreadEvents(TID)).toBeNull();

    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(jsonResponse({ error: 'unexpected' })),
      events: Promise.resolve(jsonResponse({ error: 'unexpected' })),
      startedAt: 10,
    };
    expect(await consumePreloadedThreadSummary(TID)).toBeNull();
    expect(await consumePreloadedThreadEvents(TID)).toBeNull();
  });

  it('discards the preload after restore admission completes so a post-hello open never applies a pre-stream snapshot', () => {
    installRestoreAdmission({
      wait: () => Promise.resolve(),
      ready: () => true,
      phase: () => 'admitted',
      provisional: () => false,
    });
    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(jsonResponse({ thread_id: TID })),
      events: Promise.resolve(jsonResponse({ events: [] })),
      startedAt: 10,
    };

    expect(consumePreloadedThreadSummary(TID)).toBeNull();
    expect(window.__lucidosDeepLinkPreload).toBeUndefined();
    expect(consumeProvisionalReads()).toBe(false);
  });

  it('marks a provisional read for restore admission when consuming during provisional boot', async () => {
    installRestoreAdmission({
      wait: () => Promise.resolve(),
      ready: () => false,
      phase: () => 'awaiting-hello',
      provisional: () => true,
    });
    window.__lucidosDeepLinkPreload = {
      threadId: TID,
      summary: Promise.resolve(jsonResponse({ thread_id: TID })),
      events: null,
      startedAt: 10,
    };

    await consumePreloadedThreadSummary(TID);
    expect(consumeProvisionalReads()).toBe(true);
  });
});
