// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { StoreTab } from '../StoreTab';
import { installedPlugins, marketplaceCatalog, pluginsInstalledOnly } from '../../../store/store';

vi.mock('../../../store/actions/plugin-marketplaces', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../../store/actions/plugin-marketplaces')>(),
  refreshPluginCatalog: vi.fn(),
}));
vi.mock('../../../store/actions/plugins', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../../store/actions/plugins')>(),
  loadInstalledPlugins: vi.fn(),
}));

const host = document.createElement('div');

afterEach(() => {
  act(() => { render(null, host); });
  pluginsInstalledOnly.value = false;
  marketplaceCatalog.value = { status: 'not-loaded' };
  installedPlugins.value = { status: 'not-loaded' };
});

it('lists installed plugins from their own projection when the catalog fails', () => {
  marketplaceCatalog.value = { status: 'failed', error: 'Catalog unavailable' };
  installedPlugins.value = { status: 'loaded', data: [{
    id: 'installed-plugin', name: 'Installed Plugin', version: '1.0.0', content: [], files: [],
    media: { screenshots: [], videos: [], problems: [] },
  }] };
  pluginsInstalledOnly.value = true;
  act(() => { render(<StoreTab />, host); });
  expect(host.querySelector('[data-plugin-id="installed-plugin"]')?.textContent).toContain('Installed Plugin');
  expect(host.textContent).not.toContain('Catalog unavailable');

  act(() => { pluginsInstalledOnly.value = false; });
  expect(host.querySelector('[data-plugin-id="installed-plugin"]')).toBeNull();
  expect(host.textContent).toContain('Catalog unavailable');
});
