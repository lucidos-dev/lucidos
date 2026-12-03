// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../api/client', async (original) => ({
  ...(await original<typeof import('../../../api/client')>()),
  getPiInstallStatus: vi.fn(),
}));

import { getPiInstallStatus, type PiInstallStatus } from '../../../api/client';
import { PI_STATUS_POLL_MS } from '../../../hooks/usePiInstallStatus';
import { usePiUsable } from '../usePiUsable';
import USE_PI_USABLE from '../usePiUsable.ts?raw';
import PI_BINARY_ROW from '../../settings/PiBinaryRow.tsx?raw';

let host: HTMLDivElement;
let pi: ReturnType<typeof usePiUsable>;

function Probe() {
  pi = usePiUsable(true);
  return null;
}

function status(state: PiInstallStatus['state']): PiInstallStatus {
  return {
    state,
    pinned_version: '1.0.0',
    archive_size_bytes: null,
    source_host: 'example.com',
    installed_version: null,
    last_error: null,
    unmanaged: false,
    path: null,
    update_pending: false,
  };
}

async function settle(): Promise<void> {
  await act(async () => { await Promise.resolve(); });
}

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  vi.mocked(getPiInstallStatus).mockReset();
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.useRealTimers();
});

async function waitOnePoll(): Promise<void> {
  await act(async () => { await vi.advanceTimersByTimeAsync(PI_STATUS_POLL_MS); });
  await settle();
}

it('keeps checking while a different workspace installs the shared pi', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  vi.mocked(getPiInstallStatus)
    .mockResolvedValueOnce(status('installing'))
    .mockResolvedValueOnce(status('installing'))
    .mockResolvedValueOnce(status('installed'));
  await act(async () => { render(<Probe />, host); });
  await settle();
  expect(pi.usable).toBe(false);

  await waitOnePoll();
  expect(pi.usable).toBe(false);
  await waitOnePoll();
  expect(pi.usable).toBe(true);

  await waitOnePoll();
  expect(getPiInstallStatus).toHaveBeenCalledTimes(3);
});

it.each([
  ['usePiUsable.ts', USE_PI_USABLE],
  ['PiBinaryRow.tsx', PI_BINARY_ROW],
])('%s reads the status through the one shared hook and keeps no clock of its own', (_file, source) => {
  expect(source).toMatch(/usePiInstallStatus\(/);
  expect(source).not.toMatch(/setInterval\s*\(|setTimeout\s*\(|getPiInstallStatus/);
});

it('a recheck picks up a Pi installed since the composer loaded', async () => {
  vi.mocked(getPiInstallStatus).mockResolvedValueOnce(status('not-installed'));
  await act(async () => { render(<Probe />, host); });
  await settle();
  expect(pi.usable).toBe(false);

  vi.mocked(getPiInstallStatus).mockResolvedValueOnce(status('installed'));
  await act(async () => { pi.recheck(); });
  await settle();
  expect(pi.usable).toBe(true);
});

it('Pi stays listed while a recheck is in flight', async () => {
  vi.mocked(getPiInstallStatus).mockResolvedValueOnce(status('installed'));
  await act(async () => { render(<Probe />, host); });
  await settle();
  expect(pi.usable).toBe(true);

  let land: (value: PiInstallStatus) => void = () => {};
  vi.mocked(getPiInstallStatus).mockReturnValueOnce(new Promise((resolve) => { land = resolve; }));
  await act(async () => { pi.recheck(); });
  expect(pi.usable).toBe(true);

  await act(async () => { land(status('not-installed')); });
  await settle();
  expect(pi.usable).toBe(false);
});

it('reports known as false until the initial Pi status fetch settles', async () => {
  let land: (value: PiInstallStatus) => void = () => {};
  vi.mocked(getPiInstallStatus).mockReturnValueOnce(new Promise((resolve) => { land = resolve; }));
  await act(async () => { render(<Probe />, host); });
  expect(pi.known).toBe(false);
  expect(pi.usable).toBe(false);

  await act(async () => { land(status('installed')); });
  await settle();
  expect(pi.known).toBe(true);
  expect(pi.usable).toBe(true);
});
