import { describe, it, expect, vi } from 'vitest';
import type { Loadable, Notification } from '../../store/types';

vi.mock('../../api/client', () => ({
  getNotifications: vi.fn().mockResolvedValue({ notifications: [], unread_count: 0, has_more: false }),
  getNotification: vi.fn(),
  markNotificationRead: vi.fn(),
  markAllNotificationsRead: vi.fn(),
  isTransportError: () => false,
}));

const { notificationsTabSource, notificationsTabIsLoading, rowTapBypassesDetail } = await import('./NotificationsView');
const { unreadNotifications, notifications, unreadCount, servedNotifications, servedUnreadNotifications } = await import('../../store/store');

function n(id: string, read: boolean): Notification {
  return { id, title: id, message: id, read, created_at: new Date().toISOString() };
}

describe('notificationsTabSource — single source of truth for the Unread tab', () => {
  const unread: Loadable<Notification[]> = { status: 'loaded', data: [n('u1', false), n('u2', false)] };
  const all: Loadable<Notification[]> = { status: 'loaded', data: [n('a1', true), n('u1', false)] };

  it('renders the unread set (the bell + app-icon badge source) on the "Unread" tab', () => {
    expect(notificationsTabSource('unread', unread, all)).toBe(unread);
  });

  it('renders the paginated browse list on the "All" tab', () => {
    expect(notificationsTabSource('all', unread, all)).toBe(all);
  });

  it("the Unread tab's item count IS the bell-badge count (cannot disagree)", () => {
    servedUnreadNotifications.value = { status: 'loaded', data: [n('u1', false), n('u2', false), n('u3', false)] };
    servedNotifications.value = { status: 'loaded', data: [n('a1', true)] };

    const tab = notificationsTabSource('unread', unreadNotifications.value, notifications.value);
    const rendered = tab.status === 'loaded' ? tab.data.length : 0;

    expect(rendered).toBe(unreadCount.value);
    expect(rendered).toBe(3);
  });
});

describe('rowTapBypassesDetail: when a row needs its own way into the detail view', () => {
  const row = (tap?: unknown) => ({ id: 'n1', thread_id: 't1', tap: tap as Notification['tap'] });

  it('offers the detail for every tap that acts instead of opening it', () => {
    expect(rowTapBypassesDetail(row({ kind: 'navigate', to: { target: 'thread', id: 't' } }))).toBe(true);
    expect(rowTapBypassesDetail(row({ kind: 'judge-gate' }))).toBe(true);
    expect(rowTapBypassesDetail(row({ kind: 'undo-config-change', event_id: '00000000-0000-0000-0000-000000000001' }))).toBe(true);
  });

  it('adds nothing when the row tap already opens the detail', () => {
    expect(rowTapBypassesDetail(row())).toBe(false);
    expect(rowTapBypassesDetail(row({ kind: 'modal' }))).toBe(false);
    expect(rowTapBypassesDetail(row({ kind: 'undo-config-change', event_id: 'not-a-uuid' }))).toBe(false);
  });
});

describe('notificationsTabIsLoading: what the panel owes a skeleton', () => {
  it("counts 'not-loaded' as loading, on either tab", () => {
    expect(notificationsTabIsLoading({ status: 'not-loaded' })).toBe(true);
  });

  it("counts 'loading' as loading", () => {
    expect(notificationsTabIsLoading({ status: 'loading' })).toBe(true);
  });

  it('stops once rows land, empty ones included', () => {
    expect(notificationsTabIsLoading({ status: 'loaded', data: [] })).toBe(false);
    expect(notificationsTabIsLoading({ status: 'loaded', data: [n('a1', true)] })).toBe(false);
  });

  it('stops on failure, which the error state owns instead', () => {
    expect(notificationsTabIsLoading({ status: 'failed', error: 'nope' })).toBe(false);
  });
});
