import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { API, ApiError } from './_core';
import { fetchBootstrap } from './bootstrap';
import { getNotifications } from './settings';
import type { NotificationsResponse } from '../types';
import { engineRestarting } from '../../store/store';

const originalFetch = globalThis.fetch;
let mockFetch: ReturnType<typeof vi.fn>;

function answer(response: Response): void {
  mockFetch.mockImplementation(() => Promise.resolve(response));
}

function sentHeaders(): Headers {
  return new Headers((mockFetch.mock.calls[0][1] as RequestInit).headers);
}

beforeEach(() => {
  mockFetch = vi.fn();
  globalThis.fetch = mockFetch as unknown as typeof fetch;
  engineRestarting.value = false;
});

afterEach(() => {
  globalThis.fetch = originalFetch;
});

describe('fetchBootstrap', () => {
  it('answers the snapshot and its ETag, asking with no validator the first time', async () => {
    const snapshot = { users: { data: { users: [], you: null, team: false } } };
    answer(new Response(JSON.stringify(snapshot), { status: 200, headers: { etag: 'W/"abc"' } }));

    expect(await fetchBootstrap(null)).toEqual({ kind: 'snapshot', snapshot, etag: 'W/"abc"' });
    expect(mockFetch.mock.calls[0][0]).toBe(`${API}/bootstrap?include_changes_history=false`);
    expect(sentHeaders().has('if-none-match')).toBe(false);
  });

  it('sends the ETag it holds, and answers not-modified on a 304', async () => {
    answer(new Response(null, { status: 304 }));

    expect(await fetchBootstrap('W/"abc"')).toEqual({ kind: 'not-modified' });
    expect(sentHeaders().get('if-none-match')).toBe('W/"abc"');
  });

  it('answers route-missing on a 404, which is an engine older than the route', async () => {
    answer(new Response('Not Found', { status: 404 }));

    expect(await fetchBootstrap(null)).toEqual({ kind: 'route-missing' });
  });

  it('throws any other failure, so the caller never falls back to the burst', async () => {
    answer(new Response(JSON.stringify({ error: 'pool exhausted' }), { status: 500 }));

    const error = await fetchBootstrap(null).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).httpCode).toBe(500);
  });

  it('maps unread_notifications identically to getNotifications', async () => {
    const wirePage: NotificationsResponse = {
      notifications: [
        {
          id: '11111111-1111-1111-1111-111111111111',
          task_id: null,
          app_id: 'demo-app',
          thread_id: null,
          event_id: null,
          title: 'Build finished',
          message: 'All checks passed',
          read: false,
          created_at: '2026-12-19T12:00:00Z',
          tap: { kind: 'modal' },
        },
      ],
      unread_count: 1,
      has_more: false,
    };

    answer(new Response(JSON.stringify({ unread_notifications: { data: wirePage } }), { status: 200 }));
    const boot = await fetchBootstrap(null);
    expect(boot.kind).toBe('snapshot');
    if (boot.kind !== 'snapshot') return;
    expect('data' in boot.snapshot.unread_notifications).toBe(true);
    if (!('data' in boot.snapshot.unread_notifications)) return;

    answer(new Response(JSON.stringify(wirePage), { status: 200 }));
    const direct = await getNotifications({ limit: 10, filter: 'unread' });

    expect(boot.snapshot.unread_notifications.data).toEqual(direct);
    expect(direct.notifications[0]).toEqual({
      id: '11111111-1111-1111-1111-111111111111',
      app_id: 'demo-app',
      title: 'Build finished',
      message: 'All checks passed',
      read: false,
      created_at: '2026-12-19T12:00:00Z',
      tap: { kind: 'modal' },
    });
  });
});
