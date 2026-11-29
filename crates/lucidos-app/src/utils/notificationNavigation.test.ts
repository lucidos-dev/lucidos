// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
// @ts-expect-error
import { readFileSync } from 'node:fs';
// @ts-expect-error
import { dirname, resolve } from 'node:path';
// @ts-expect-error
import { fileURLToPath } from 'node:url';
import { EVENT_RESOLVE_MAX_WAIT_MS } from '../components/chat/deepLinkBudget';
import {
  HEIGHT_PIN_VAR,
  ROTATION_SETTLE_MS,
  trackNotificationNavigation,
} from './notificationNavigation';

const __dirname = dirname(fileURLToPath(import.meta.url));

function pendingLanding() {
  let finish: () => void = () => {};
  let fail: (reason: Error) => void = () => {};
  const promise = new Promise<void>((resolve, reject) => {
    finish = resolve;
    fail = reject;
  });
  return { promise, finish, fail };
}

const cover = () => document.querySelector('[data-notification-progress]');

afterEach(() => {
  vi.useRealTimers();
  document.body.replaceChildren();
});

describe('notification navigation cover', () => {
  it('covers the resumed page immediately and waits for landing and paint', async () => {
    vi.useFakeTimers();
    const landing = pendingLanding();
    const tracked = trackNotificationNavigation(() => landing.promise);
    expect(cover()?.textContent).toBe('Opening notification…');
    await vi.advanceTimersByTimeAsync(100);
    expect(cover()).not.toBeNull();
    landing.finish();
    await vi.advanceTimersByTimeAsync(100);
    await tracked;
    expect(cover()).toBeNull();
  });

  it('clears the cover and reports a timed-out destination', async () => {
    vi.useFakeTimers();
    const landing = pendingLanding();
    const tracked = trackNotificationNavigation(() => landing.promise);
    const rejected = expect(tracked).rejects.toThrow('The destination took too long to load.');
    await vi.advanceTimersByTimeAsync(EVENT_RESOLVE_MAX_WAIT_MS);
    expect(cover()).not.toBeNull();
    await vi.advanceTimersByTimeAsync(10_000);
    await rejected;
    expect(cover()).toBeNull();
  });

  it('keeps the newer cover through supersession and clears it on failure', async () => {
    vi.useFakeTimers();
    const old = pendingLanding();
    const latest = pendingLanding();
    const first = trackNotificationNavigation(() => old.promise);
    const second = trackNotificationNavigation(() => latest.promise);
    const rejected = expect(second).rejects.toThrow('Offline');
    old.finish();
    await vi.advanceTimersByTimeAsync(100);
    await first;
    expect(cover()).not.toBeNull();
    latest.fail(new Error('Offline'));
    await rejected;
    expect(cover()).toBeNull();
  });

  it('adopts the boot splash height pin so the status does not jump between covers', async () => {
    vi.useFakeTimers();
    const splash = document.createElement('div');
    splash.className = 'boot-splash';
    splash.style.setProperty('--boot-splash-height', '812px');
    document.body.append(splash);

    const landing = pendingLanding();
    const tracked = trackNotificationNavigation(() => landing.promise);
    const el = cover() as HTMLElement | null;
    expect(el?.style.getPropertyValue('--boot-splash-height')).toBe('812px');

    splash.style.setProperty('--boot-splash-height', '402px');
    window.dispatchEvent(new Event('resize'));
    expect(el?.style.getPropertyValue('--boot-splash-height')).toBe('402px');

    landing.finish();
    await vi.advanceTimersByTimeAsync(100);
    await tracked;
    expect(cover()).toBeNull();
  });

  it('pins its own height when no boot splash is present and re-measures on rotation', async () => {
    vi.useFakeTimers();
    let viewportWidth = 402;
    let viewportHeight = 812;
    const origWidth = Object.getOwnPropertyDescriptor(window, 'innerWidth');
    const origRect = HTMLElement.prototype.getBoundingClientRect;
    Object.defineProperty(window, 'innerWidth', { configurable: true, get: () => viewportWidth });
    HTMLElement.prototype.getBoundingClientRect = function () {
      const pinned = this.style.getPropertyValue('--boot-splash-height');
      const height = pinned ? parseFloat(pinned) : viewportHeight;
      return { height, width: viewportWidth, top: 0, left: 0, right: viewportWidth, bottom: height, x: 0, y: 0, toJSON: () => ({}) };
    };
    try {
      const landing = pendingLanding();
      const tracked = trackNotificationNavigation(() => landing.promise);
      const el = cover() as HTMLElement;
      expect(el.style.getPropertyValue('--boot-splash-height')).toBe('812px');

      viewportHeight = 874;
      window.dispatchEvent(new Event('resize'));
      expect(el.style.getPropertyValue('--boot-splash-height')).toBe('812px');

      viewportWidth = 874;
      viewportHeight = 402;
      window.dispatchEvent(new Event('resize'));
      expect(el.style.getPropertyValue('--boot-splash-height')).toBe('402px');

      landing.finish();
      await vi.advanceTimersByTimeAsync(100);
      await tracked;
    } finally {
      HTMLElement.prototype.getBoundingClientRect = origRect;
      if (origWidth) Object.defineProperty(window, 'innerWidth', origWidth);
    }
  });

  it('pins HEIGHT_PIN_VAR and ROTATION_SETTLE_MS to the inline boot splash script in index.html', () => {
    const html = readFileSync(resolve(__dirname, '../../index.html'), 'utf8');
    const pinScript = html
      .split('<script>')
      .find((block: string) => block.split('</script>')[0].includes(HEIGHT_PIN_VAR))
      ?.split('</script>')[0];
    expect(pinScript).toBeDefined();
    expect(pinScript).toContain(`var ROTATION_SETTLE_MS = ${ROTATION_SETTLE_MS};`);
  });
});
