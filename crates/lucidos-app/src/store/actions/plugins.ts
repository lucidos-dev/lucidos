import { workspaceState } from '../workspaceState';
import { installedPlugins, panelOverlay } from '../store';
import { failedIfFresh, setLoadingIfFresh } from '../types';
import type { MarketplacePlugin } from '../types';
import { revealContentPane } from './pane';
import { pushNavState } from './navigation';
import { fetchInstalledPlugins, retryTransient } from '../../api/client';
import { loadSlice, type SliceOf } from '../bootstrapSliceLoads';

const loadSeq = workspaceState(() => 0);

export const installedPluginsSlice: SliceOf<'installed_plugins', number> = {
  begin: () => {
    const seq = ++loadSeq.current;
    setLoadingIfFresh(installedPlugins);
    return seq;
  },
  apply: ({ plugins }, seq) => {
    if (seq !== loadSeq.current) return;
    installedPlugins.value = { status: 'loaded', data: plugins };
  },
  fail: (e, seq) => {
    if (seq !== loadSeq.current) return;
    installedPlugins.value = failedIfFresh(installedPlugins.peek(), e);
  },
};

export function loadInstalledPlugins(): Promise<void> {
  return loadSlice('installed_plugins', installedPluginsSlice, () => retryTransient(() => fetchInstalledPlugins()));
}

export function openPluginDetail(plugin: MarketplacePlugin): void {
  panelOverlay.value = {
    type: 'plugin-detail',
    marketplaceId: plugin.marketplace_id,
    pluginId: plugin.id,
    name: plugin.name,
  };
  revealContentPane();
  pushNavState();
}
