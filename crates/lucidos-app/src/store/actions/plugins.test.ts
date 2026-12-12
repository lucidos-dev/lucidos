import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { InstalledPlugin } from '../types';

const fetchInstalledPlugins = vi.fn();
vi.mock('../../api/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../api/client')>();
  return { ...actual, fetchInstalledPlugins };
});
const revealContentPane = vi.fn();
vi.mock('./pane', () => ({ revealContentPane }));
const pushNavState = vi.fn();
vi.mock('./navigation', () => ({ pushNavState }));

const { installedPlugins, panelOverlay } = await import('../store');
const { loadInstalledPlugins, openPluginDetail } = await import('./plugins');

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function plugin(id: string): InstalledPlugin {
  return { id, name: id, version: '1.0.0', content: [], files: [] } as unknown as InstalledPlugin;
}

describe('loadInstalledPlugins', () => {
  beforeEach(() => {
    fetchInstalledPlugins.mockReset();
    installedPlugins.value = { status: 'not-loaded' };
  });

  it('keeps the newest request when an older response lands last', async () => {
    const older = deferred<{ plugins: InstalledPlugin[] }>();
    const newer = deferred<{ plugins: InstalledPlugin[] }>();
    fetchInstalledPlugins.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);

    const first = loadInstalledPlugins();
    const second = loadInstalledPlugins();
    newer.resolve({ plugins: [plugin('after-install')] });
    await second;
    older.resolve({ plugins: [] });
    await first;

    expect(installedPlugins.value).toEqual({ status: 'loaded', data: [plugin('after-install')] });
  });

  it('ignores a stale failure behind a newer success', async () => {
    const older = deferred<{ plugins: InstalledPlugin[] }>();
    fetchInstalledPlugins
      .mockReturnValueOnce(older.promise)
      .mockResolvedValueOnce({ plugins: [plugin('kept')] });

    const first = loadInstalledPlugins();
    await loadInstalledPlugins();
    older.reject(new Error('boom'));
    await first;

    expect(installedPlugins.value).toEqual({ status: 'loaded', data: [plugin('kept')] });
  });

  it('keeps the loaded list when a background refresh fails', async () => {
    installedPlugins.value = { status: 'loaded', data: [plugin('already-loaded')] };
    fetchInstalledPlugins.mockRejectedValue(new DOMException('Request timed out after 10000ms', 'TimeoutError'));

    await loadInstalledPlugins();

    expect(installedPlugins.value).toEqual({ status: 'loaded', data: [plugin('already-loaded')] });
    expect(fetchInstalledPlugins).toHaveBeenCalledTimes(2);
  });

  it('surfaces failure when the initial load fails', async () => {
    fetchInstalledPlugins.mockRejectedValue(new DOMException('Request timed out after 10000ms', 'TimeoutError'));

    await loadInstalledPlugins();

    expect(installedPlugins.value).toEqual({ status: 'failed', error: 'request timed out' });
    expect(fetchInstalledPlugins).toHaveBeenCalledTimes(2);
  });

  it('recovers when a transient timeout succeeds on retry', async () => {
    fetchInstalledPlugins
      .mockRejectedValueOnce(new DOMException('Request timed out after 10000ms', 'TimeoutError'))
      .mockResolvedValueOnce({ plugins: [plugin('recovered')] });

    await loadInstalledPlugins();

    expect(installedPlugins.value).toEqual({ status: 'loaded', data: [plugin('recovered')] });
    expect(fetchInstalledPlugins).toHaveBeenCalledTimes(2);
  });
});

describe('openPluginDetail', () => {
  it('lands the plugin detail page, reveals the pane and records history', () => {
    openPluginDetail({ marketplace_id: 'mkt', id: 'habit-tracker', name: 'Habit Tracker' } as never);
    expect(panelOverlay.value).toEqual({
      type: 'plugin-detail',
      marketplaceId: 'mkt',
      pluginId: 'habit-tracker',
      name: 'Habit Tracker',
    });
    expect(revealContentPane).toHaveBeenCalledOnce();
    expect(pushNavState).toHaveBeenCalledOnce();
  });
});
