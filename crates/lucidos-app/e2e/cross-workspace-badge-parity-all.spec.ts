import { test, expect } from './fixtures';
import { assertHealthy, navigateToApp } from './helpers';
import { clearNotifications } from './db-helpers';

declare global {
  interface Window {
    __lastBadge?: number | null;
    __emitBadgeEvent?: (frame: { type: string }) => void;
    __badgeEventSourceCount?: number;
  }
}

test('rendered header badge and navigator.setAppBadge stay in parity across events and reconnect', async ({ page }) => {
  await assertHealthy(page);
  clearNotifications();

  let localOtherUnread = 2;
  let remoteNotesUnread = 3;

  await page.addInitScript(() => {
    window.__lastBadge = null;
    window.__badgeEventSourceCount = 0;

    Object.defineProperty(navigator, 'setAppBadge', {
      configurable: true,
      value: (count?: number) => {
        window.__lastBadge = count ?? 0;
        return Promise.resolve();
      },
    });
    Object.defineProperty(navigator, 'clearAppBadge', {
      configurable: true,
      value: () => {
        window.__lastBadge = 0;
        return Promise.resolve();
      },
    });

    const NativeEventSource = window.EventSource;
    let badgeEs: { onmessage: ((ev: MessageEvent) => void) | null } | null = null;
    window.__emitBadgeEvent = (frame: { type: string }) => {
      badgeEs?.onmessage?.({ data: JSON.stringify(frame) } as MessageEvent);
    };

    class PatchedEventSource {
      onmessage: ((ev: MessageEvent) => void) | null = null;
      onerror: ((ev: Event) => void) | null = null;
      onopen: ((ev: Event) => void) | null = null;
      readyState = 1;
      private inner: EventSource | null = null;

      constructor(url: string | URL, init?: EventSourceInit) {
        const href = String(url);
        if (href.includes('/~/api/v1/control/badge-events')) {
          window.__badgeEventSourceCount = (window.__badgeEventSourceCount ?? 0) + 1;
          badgeEs = this;
          setTimeout(() => {
            this.onmessage?.({ data: JSON.stringify({ type: 'StreamHello' }) } as MessageEvent);
          }, 0);
          return;
        }
        const native = new NativeEventSource(url, init);
        this.inner = native;
        native.onmessage = (ev) => this.onmessage?.(ev);
        native.onerror = (ev) => this.onerror?.(ev);
        native.onopen = (ev) => this.onopen?.(ev);
      }

      addEventListener(type: string, listener: EventListenerOrEventListenerObject) {
        this.inner?.addEventListener(type, listener);
      }

      removeEventListener(type: string, listener: EventListenerOrEventListenerObject) {
        this.inner?.removeEventListener(type, listener);
      }

      close() {
        this.readyState = 2;
        this.inner?.close();
      }
    }

    Object.defineProperty(window, 'EventSource', {
      configurable: true,
      writable: true,
      value: PatchedEventSource,
    });
  });

  await page.route('**/*', async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (request.isNavigationRequest() && url.pathname === '/') {
      const response = await route.fetch();
      const html = (await response.text()).replace(/<base\s[^>]*>/g, '');
      await route.fulfill({ response, body: html.replace('<head>', '<head><base href="/dev/">') });
    } else if (url.pathname.startsWith('/dev/')) {
      url.pathname = url.pathname.slice('/dev'.length);
      await route.fulfill({ response: await route.fetch({ url: url.toString() }) });
    } else {
      await route.fallback();
    }
  });

  await page.route('**/~/api/v1/control/workspaces', (route) =>
    route.fulfill({
      json: {
        workspaces: [
          { id: 'dev', name: 'Dev', health: 'healthy', autostart: false, unread_count: 0 },
          { id: 'other', name: 'Other', health: 'healthy', autostart: false, unread_count: localOtherUnread },
        ],
      },
    }),
  );

  await page.route('**/~/api/v1/remote-workspaces', (route) =>
    route.fulfill({
      json: [
        {
          gateway: 'cloud',
          host: 'remote.example.test',
          state: 'reachable',
          workspaces: [
            { id: 'notes', name: 'Remote notes', health: 'healthy', unread_count: remoteNotesUnread },
          ],
        },
      ],
    }),
  );

  await navigateToApp(page);

  const badge = page.locator('.brand-unread-badge:visible').first();
  await expect(badge).toHaveText('5', { timeout: 10_000 });
  await expect.poll(() => page.evaluate(() => window.__lastBadge)).toBe(5);
  await expect.poll(() => page.evaluate(() => window.__badgeEventSourceCount)).toBe(1);

  remoteNotesUnread = 6;
  await page.evaluate(() => window.__emitBadgeEvent?.({ type: 'RemoteChanged' }));
  await expect(badge).toHaveText('8');
  await expect.poll(() => page.evaluate(() => window.__lastBadge)).toBe(8);

  localOtherUnread = 4;
  await page.evaluate(() => window.__emitBadgeEvent?.({ type: 'LocalChanged' }));
  await expect(badge).toHaveText('10');
  await expect.poll(() => page.evaluate(() => window.__lastBadge)).toBe(10);

  localOtherUnread = 0;
  remoteNotesUnread = 0;
  await page.evaluate(() => window.__emitBadgeEvent?.({ type: 'StreamHello' }));
  await expect(page.locator('.brand-unread-badge:visible')).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => window.__lastBadge)).toBe(0);
});
