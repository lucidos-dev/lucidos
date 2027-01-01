// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { BrandMenuButton, openBrandMenu } from './HeaderMark';
import { engineBuilding, engineBuildDetail, servedUnreadNotifications } from '../../store/store';

let host: HTMLDivElement | undefined;
afterEach(() => {
  if (host) { render(null, host); host.remove(); host = undefined; }
  engineBuilding.value = false;
  engineBuildDetail.value = null;
  servedUnreadNotifications.value = { status: 'not-loaded' };
  vi.useRealTimers();
});

it('advances the desktop build tooltip without another status read', async () => {
  vi.useFakeTimers();
  vi.setSystemTime(100_000);
  engineBuilding.value = true;
  engineBuildDetail.value = { elapsedMs: 5_000, anchoredAt: Date.now(), pendingCommits: null };
  host = document.createElement('div');
  document.body.append(host);
  await act(async () => { render(<BrandMenuButton placement="brand" />, host!); });
  const tooltip = () => host!.querySelector('button')!.getAttribute('data-tooltip-rows');
  expect(tooltip()).toContain('5s');
  await act(async () => { vi.advanceTimersByTime(2_000); });
  expect(tooltip()).toContain('7s');
});

it('speaks the unread count on the button even though the badge is hidden from assistive tech', async () => {
  host = document.createElement('div');
  document.body.append(host);
  servedUnreadNotifications.value = {
    status: 'loaded',
    data: [{ id: 'notice-1', title: 'Update', message: 'A new update', read: false, created_at: '2026-01-01T00:00:00Z' }],
  };
  await act(async () => { render(<BrandMenuButton placement="row" />, host!); });
  const button = host.querySelector('button');
  const badge = host.querySelector('.brand-unread-badge');
  expect(button?.getAttribute('aria-label')).toContain('1 unread notification');
  expect(badge?.textContent).toBe('1');
  expect(badge?.getAttribute('aria-hidden')).toBe('true');
});

it('focuses the first menu item when opened by the keyboard shortcut', async () => {
  Object.defineProperty(window, 'innerWidth', { value: 1280, configurable: true, writable: true });
  host = document.createElement('div');
  host.className = 'pane-header-brand';
  document.body.append(host);
  await act(async () => { render(<BrandMenuButton placement="brand" />, host!); });
  openBrandMenu();
  await vi.waitFor(() => {
    const firstItem = document.querySelector<HTMLElement>('.brand-menu [role="menuitem"]');
    expect(firstItem).not.toBeNull();
    expect(document.activeElement).toBe(firstItem);
  });
});
