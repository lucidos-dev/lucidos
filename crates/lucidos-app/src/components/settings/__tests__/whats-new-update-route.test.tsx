// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

const mocks = vi.hoisted(() => ({
  isTauri: vi.fn(() => false),
  thisDeviceIsMobile: vi.fn(() => false),
  engineChangelog: vi.fn(),
}));

vi.mock('../../../utils/platform', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/platform')>()),
  isTauri: mocks.isTauri,
  thisDeviceIsMobile: mocks.thisDeviceIsMobile,
}));
vi.mock('../../../utils/tauri', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/tauri')>()),
  setTitlebarColor: vi.fn().mockResolvedValue(undefined),
  windowReadyToShow: vi.fn(),
}));
vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  engineChangelog: mocks.engineChangelog,
}));

import { WhatsNewPage } from '../WhatsNewPage';
import {
  appUpdateProgress,
  changelogReleases,
  latestTauriAppNotes,
  lucidosRelease,
  releaseCheck,
  relayedUpdate,
  updateRelay,
  whatsNewSeenRelease,
  whatsNewTargetRelease,
} from '../../../store/store';
import { isNewerVersion } from '../../../utils/version';
import type { ChangelogRelease } from '../../../api/client';
import type { ReleaseCheck } from '../../../api/client/control';

const RELEASES: ChangelogRelease[] = [
  { version: '0.31.1', date: '2026-08-27', notes: '### Fixed\n\n- a thing' },
  { version: '0.31.0', date: '2026-08-26', notes: '### Added\n\n- another thing' },
];

function gateway(over: Partial<ReleaseCheck> = {}): ReleaseCheck {
  return {
    enabled: true,
    supported: true,
    current_version: '0.31.0',
    checked_at: null,
    last_error: null,
    latest: null,
    update_address: null,
    update_address_error: null,
    ...over,
  };
}

describe('What’s New offers a route to every release it marks', () => {
  let host: HTMLElement;

  function row(version: string) {
    const el = host.querySelector(`[data-release="${version}"]`);
    return {
      mark: el?.querySelector('.whats-new-mark')?.textContent ?? null,
      action: el?.querySelector('.whats-new-release-action')?.textContent ?? null,
    };
  }

  const controls = () => host.querySelectorAll('.whats-new-release-action');

  beforeEach(async () => {
    host = document.createElement('div');
    document.body.appendChild(host);
    mocks.isTauri.mockReturnValue(false);
    mocks.thisDeviceIsMobile.mockReturnValue(false);
    updateRelay.value = null;
    mocks.engineChangelog.mockReset().mockResolvedValue(RELEASES);
    changelogReleases.value = { status: 'loaded', data: RELEASES };
    lucidosRelease.value = '0.31.0';
    latestTauriAppNotes.value = null;
    appUpdateProgress.value = null;
    whatsNewTargetRelease.value = null;
    releaseCheck.value = gateway();
    relayedUpdate.value = null;
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    whatsNewSeenRelease.value = null;
    localStorage.removeItem('lucidos-whats-new-seen-release');
    localStorage.removeItem('lucidos.relayed-update');
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  async function draw() {
    render(<WhatsNewPage />, host);
    await vi.waitFor(() => expect(mocks.engineChangelog).toHaveBeenCalled());
  }

  it('puts a control beside, not inside, the release toggle', async () => {
    await draw();
    expect(row('0.31.1')).toEqual({ mark: 'Newer', action: 'How to Update' });
    const action = host.querySelector('button.whats-new-release-action');
    const toggle = host.querySelector('[data-release="0.31.1"] button.whats-new-release-header');
    expect(action).not.toBeNull();
    expect(toggle?.parentElement).toBe(action?.parentElement);
  });

  it('scrolls to a linked release once it loads and consumes the link for this visit only', async () => {
    let answer!: (rows: ChangelogRelease[]) => void;
    mocks.engineChangelog.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
    changelogReleases.value = { status: 'not-loaded' };
    whatsNewTargetRelease.value = '0.31.1';
    vi.stubGlobal('CSS', { escape: (value: string) => value });
    const scrolled: (string | null)[] = [];
    const descriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollIntoView');
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      configurable: true,
      value(this: HTMLElement) { scrolled.push(this.getAttribute('data-release')); },
    });
    const toggle = () => host.querySelector<HTMLButtonElement>('[data-release="0.31.1"] .whats-new-release-header');
    try {
      act(() => { render(<WhatsNewPage />, host); });
      expect(whatsNewTargetRelease.value).toBeNull();
      expect(scrolled).toEqual([]);
      await act(async () => { answer(RELEASES); });
      expect(scrolled).toEqual(['0.31.1']);
      expect(toggle()?.getAttribute('aria-expanded')).toBe('true');
      act(() => { toggle()!.click(); });
      expect(toggle()?.getAttribute('aria-expanded')).toBe('false');
      act(() => { render(null, host); });
      await act(async () => { render(<WhatsNewPage />, host); });
      expect(toggle()?.getAttribute('aria-expanded')).toBe('false');
      expect(scrolled).toEqual(['0.31.1']);
    } finally {
      if (descriptor) Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', descriptor);
      else Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
    }
  });

  it('marks a release read only after both the notes and the running version are known', async () => {
    whatsNewSeenRelease.value = '0.30.0';
    changelogReleases.value = { status: 'not-loaded' };
    mocks.engineChangelog.mockRejectedValueOnce(new Error('offline'));
    act(() => { render(<WhatsNewPage />, host); });
    await vi.waitFor(() => expect(host.textContent).toContain('offline'));
    expect(whatsNewSeenRelease.value).toBe('0.30.0');

    act(() => {
      lucidosRelease.value = null;
      changelogReleases.value = { status: 'loaded', data: RELEASES };
    });
    expect(whatsNewSeenRelease.value).toBe('0.30.0');
    act(() => { lucidosRelease.value = '0.31.0'; });
    expect(whatsNewSeenRelease.value).toBe('0.31.0');
  });

  it('opens the running release when the version arrives after the notes', async () => {
    lucidosRelease.value = null;
    await act(async () => { render(<WhatsNewPage />, host); });
    const expanded = () => [...host.querySelectorAll('.whats-new-release-header[aria-expanded="true"]')]
      .map((toggle) => toggle.closest('[data-release]')?.getAttribute('data-release'));
    expect(expanded()).toEqual([]);
    act(() => { lucidosRelease.value = '0.31.0'; });
    expect(expanded()).toEqual(['0.31.0']);
  });

  it('installs the release it names, in a client that can', async () => {
    mocks.isTauri.mockReturnValue(true);
    await draw();
    expect(row('0.31.1')).toEqual({ mark: null, action: 'Update & Restart' });
  });

  it('never offers to check for a release it has already named', async () => {
    for (const tauri of [true, false]) {
      for (const check of [gateway(), gateway({ supported: false })]) {
        mocks.isTauri.mockReturnValue(tauri);
        releaseCheck.value = check;
        render(null, host);
        await draw();
        const label = `${tauri}/${check.supported}`;
        expect(controls(), label).toHaveLength(1);
        expect(controls()[0].textContent, label).toBe(
          tauri ? 'Update & Restart' : 'How to Update',
        );
      }
    }
  });

  it('offers the relay for a release the gateway has not polled yet', async () => {
    updateRelay.value = { client: { version: '0.31.0', blocker: null }, request: null };
    for (const mobile of [true, false]) {
      mocks.thisDeviceIsMobile.mockReturnValue(mobile);
      render(null, host);
      await draw();
      expect(row('0.31.1'), `mobile=${mobile}`).toEqual({ mark: 'Newer', action: 'Update Desktop App' });
    }
  });

  it('requires the changelog release after a cut-off relay request', async () => {
    updateRelay.value = { client: { version: '0.31.0', blocker: null }, request: null };
    const fetch = vi.fn()
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce({ ok: true, json: async () => ({ release_check: gateway({ current_version: '0.31.1-rc.1' }) }) })
      .mockResolvedValueOnce({ ok: true, json: async () => ({ release_check: gateway({ current_version: '0.31.1' }) }) });
    vi.stubGlobal('fetch', fetch);
    await draw();
    vi.useFakeTimers();
    await act(async () => { host.querySelector<HTMLButtonElement>('.whats-new-release-action')!.click(); });
    expect(fetch).toHaveBeenCalledWith('/~/api/v1/control/update-relay', expect.objectContaining({ method: 'POST' }));
    await vi.advanceTimersByTimeAsync(0);
    expect(relayedUpdate.value?.version).toBe('0.31.1');
    expect(appUpdateProgress.value?.phase).toBe('checking');
    await vi.advanceTimersByTimeAsync(2_000);
    expect(relayedUpdate.value).not.toBeNull();
    expect(appUpdateProgress.value?.phase).toBe('checking');
    await vi.advanceTimersByTimeAsync(2_000);
    expect(relayedUpdate.value).toBeNull();
    expect(appUpdateProgress.value).toBeNull();
  });

  it('keeps the old answer when the desktop app cannot take it', async () => {
    mocks.thisDeviceIsMobile.mockReturnValue(true);
    for (const desktop of [
      null,
      { client: null, request: null },
      { client: { version: '0.31.0', blocker: 'needs an admin password' }, request: null },
    ]) {
      updateRelay.value = desktop;
      render(null, host);
      await draw();
      expect(row('0.31.1').action, JSON.stringify(desktop)).toBe('How to Update');
    }
  });

  it('routes a source checkout to the page that can answer', async () => {
    releaseCheck.value = gateway({ supported: false });
    await draw();
    expect(row('0.31.1')).toEqual({ mark: 'Newer', action: 'How to Update' });
  });

  it('carries one control however many releases are ahead', async () => {
    lucidosRelease.value = '0.30.0';
    await draw();
    expect(controls()).toHaveLength(1);
    expect(row('0.31.1').action).toBe('How to Update');
    expect(row('0.31.0')).toEqual({ mark: 'Newer', action: null });
  });

  it('offers no control on the newest release', async () => {
    lucidosRelease.value = '0.31.1';
    await draw();
    expect(controls()).toHaveLength(0);
    expect(row('0.31.1').mark).toBe('Running');
  });

  it('offers no control while an install is running', async () => {
    appUpdateProgress.value = { version: '0.31.1', phase: 'installing' };
    await draw();
    expect(controls()).toHaveLength(0);
  });

  it('never lists a release ahead of the reader without a control on screen', async () => {
    for (const tauri of [true, false]) {
      for (const check of [gateway(), gateway({ supported: false })]) {
        for (const running of ['0.30.0', '0.31.0', '0.31.1']) {
          mocks.isTauri.mockReturnValue(tauri);
          releaseCheck.value = check;
          lucidosRelease.value = running;
          render(null, host);
          await draw();
          const ahead = RELEASES.some((r) => isNewerVersion(r.version, running));
          const label = `${tauri}/${check.supported}/${running}`;
          expect(controls().length, label).toBe(ahead ? 1 : 0);
        }
      }
    }
  });
});
