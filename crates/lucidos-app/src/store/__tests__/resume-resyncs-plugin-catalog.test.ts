import { describe, expect, it, vi } from 'vitest';
import type { BootstrapRead, BootstrapSnapshot } from '../../api/client/bootstrap';
import { bootstrapSlices } from '../bootstrapSlices';
import { marketplaceCatalog, connectionStatus, threadsLoaded } from '../store';
import { handleResume } from '../actions/connection';

const { fetchBootstrap, fetchPluginCatalog } = vi.hoisted(() => ({
  fetchBootstrap: vi.fn<() => Promise<BootstrapRead>>(),
  fetchPluginCatalog: vi.fn(),
}));
vi.mock('../../api/client/bootstrap', () => ({ fetchBootstrap }));
vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  checkHealth: vi.fn().mockResolvedValue({ status: 'loaded', data: { workspace: 'test' } }),
  fetchPluginCatalog,
}));
vi.mock('../actions/thread-list-refresh', () => ({ refreshThreadList: vi.fn() }));
vi.mock('../actions/thread-stream', () => ({ connectThreadEvents: vi.fn(), reviveThreadEvents: vi.fn() }));

const catalog = {
  marketplaces: [], plugins: [], errors: [], scanned_at: null, scanning: false, scan_error: null,
};

describe('resume sync', () => {
  it('settles a scan missed while away from the snapshot, not a narrow catalog read', async () => {
    connectionStatus.value = 'connected';
    threadsLoaded.value = true;
    marketplaceCatalog.value = { status: 'loaded', data: { ...catalog, scanning: true } };
    const unavailable = Object.fromEntries(Object.keys(bootstrapSlices()).map(key => [
      key, { error: { http_code: 503, message: 'unavailable' } },
    ])) as unknown as BootstrapSnapshot;
    fetchBootstrap.mockResolvedValue({
      kind: 'snapshot', etag: null,
      snapshot: { ...unavailable, plugin_catalog: { data: catalog } },
    });
    fetchPluginCatalog.mockResolvedValue(catalog);

    await handleResume();

    await vi.waitFor(() => expect(marketplaceCatalog.value).toEqual({ status: 'loaded', data: catalog }));
    expect(fetchBootstrap).toHaveBeenCalledOnce();
    expect(fetchPluginCatalog).not.toHaveBeenCalled();
  });
});
