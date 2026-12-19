import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { MarketplaceCatalog, MarketplacePlugin, TriggerInfo } from '../types';

const api = vi.hoisted(() => ({
  addPluginMarketplace: vi.fn(),
  fetchInstalledPlugins: vi.fn(),
  getPreferences: vi.fn(),
  listTriggers: vi.fn(),
  setPreference: vi.fn(),
  stagePluginInstall: vi.fn(),
  confirmPluginInstall: vi.fn(),
}));
vi.mock('../../api/client', async (original) => ({
  ...await original<typeof import('../../api/client')>(), ...api,
}));
vi.mock('./plugin-marketplaces', async (original) => ({
  ...await original<typeof import('./plugin-marketplaces')>(),
  loadPluginCatalog: vi.fn(),
  rescanPluginCatalogAndSettle: vi.fn(),
}));
vi.mock('./navigation', async (original) => ({
  ...await original<typeof import('./navigation')>(), pushNavState: vi.fn(),
}));
vi.mock('./pane', async (original) => ({
  ...await original<typeof import('./pane')>(), revealContentPane: vi.fn(),
}));

import {
  confirmState,
  installedPlugins,
  marketplaceCatalog,
  panelOverlay,
  settleConfirm,
  showConfirm,
  toasts,
  triggers,
} from '../store';
import { offerNotifyWhenNeeded, setUpNotifyWhenNeeded } from './notify-when-needed-offer';
import { OFFICIAL_MARKETPLACE, rescanPluginCatalogAndSettle } from './plugin-marketplaces';

const official = { id: 'official', ...OFFICIAL_MARKETPLACE };
const thirdParty = { id: 'other', name: 'Other', source: 'https://example.com/plugins' };
const plugin = {
  id: 'notify-when-needed', marketplace_id: official.id, engine_compatible: true,
  source: `${official.source}#path=notify-when-needed`,
} as MarketplacePlugin;
const imitation = { ...plugin, marketplace_id: thirdParty.id, source: thirdParty.source };

function catalog(overrides: Partial<MarketplaceCatalog> = {}) {
  marketplaceCatalog.value = { status: 'loaded', data: {
    marketplaces: [thirdParty, official], plugins: [imitation, plugin], errors: [],
    scanned_at: null, scan_error: null, scanning: false, ...overrides,
  } };
}

async function answer(ok: boolean) {
  await vi.waitFor(() => expect(confirmState.value.title).toBe('Get a push when an agent needs you?'));
  settleConfirm(ok);
}

beforeEach(() => {
  vi.resetAllMocks();
  api.fetchInstalledPlugins.mockResolvedValue({ plugins: [] });
  api.getPreferences.mockResolvedValue({ preferences: {} });
  api.listTriggers.mockResolvedValue({ triggers: [] });
  api.stagePluginInstall.mockResolvedValue({ install_id: 'staged' });
  installedPlugins.value = { status: 'not-loaded' };
  triggers.value = { status: 'loaded', data: [] };
  catalog();
});
afterEach(() => {
  settleConfirm(false);
  toasts.value = [];
  panelOverlay.value = null;
});

describe('Notify When Needed setup', () => {
  it('records an explicit dismissal without starting setup', async () => {
    const pending = offerNotifyWhenNeeded();
    await answer(false);
    await pending;
    expect(api.setPreference).toHaveBeenCalledWith('notify_when_needed_offer', 'declined');
    expect(api.addPluginMarketplace).not.toHaveBeenCalled();
    expect(api.stagePluginInstall).not.toHaveBeenCalled();
  });

  it('does not treat an interrupted dialog as a decline', async () => {
    const pending = offerNotifyWhenNeeded();
    await vi.waitFor(() => expect(confirmState.value.visible).toBe(true));
    const other = showConfirm('Another question', 'OK', { variant: 'default' });
    await pending;
    settleConfirm(false);
    await other;
    expect(api.setPreference).not.toHaveBeenCalled();
  });

  it('does not ask again after a workspace decline', async () => {
    api.getPreferences.mockResolvedValue({ preferences: { notify_when_needed_offer: 'declined' } });
    await offerNotifyWhenNeeded();
    expect(confirmState.value.visible).toBe(false);
  });

  it('does not offer an already installed plugin, regardless of marketplace', async () => {
    api.fetchInstalledPlugins.mockResolvedValue({ plugins: [imitation] });
    await offerNotifyWhenNeeded();
    expect(confirmState.value.visible).toBe(false);
  });

  it('does not offer when a trigger already listens for questions', async () => {
    api.listTriggers.mockResolvedValue({ triggers: [{ on: [{ event_type: 'UserQuestionAsked' }] } as TriggerInfo] });
    await offerNotifyWhenNeeded();
    expect(confirmState.value.visible).toBe(false);
  });

  it('does not show a setup-failure toast when an automatic offer prerequisite fails', async () => {
    api.getPreferences.mockRejectedValue(new Error('offline'));
    await offerNotifyWhenNeeded();
    expect(confirmState.value.visible).toBe(false);
    expect(toasts.value).toEqual([]);
  });

  it('recognizes a .git official marketplace source without re-registering it', async () => {
    catalog({
      marketplaces: [thirdParty, { id: official.id, name: 'My Official', source: `${official.source}.git` }],
      plugins: [imitation, plugin],
    });
    const pending = offerNotifyWhenNeeded();
    await answer(true);
    await pending;
    expect(api.addPluginMarketplace).not.toHaveBeenCalled();
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it('installs a valid official row despite an unrelated scan warning in the same marketplace', async () => {
    catalog({
      errors: [{
        marketplace_id: official.id,
        marketplace_name: official.name,
        source: official.source,
        error: 'other-plugin: invalid manifest',
      }],
    });
    const pending = offerNotifyWhenNeeded();
    await answer(true);
    await pending;
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it('releases the setup lock when a scan stalls past the deadline', async () => {
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementationOnce(() => new Promise(() => {}));
    catalog({ scanning: true, plugins: [imitation] });
    await setUpNotifyWhenNeeded(5);
    expect(toasts.value.map((toast) => toast.message)).toEqual(
      expect.arrayContaining([expect.stringContaining('timed out')]),
    );
    vi.mocked(rescanPluginCatalogAndSettle).mockResolvedValueOnce(undefined);
    catalog({ scanning: false });
    await setUpNotifyWhenNeeded(5);
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it('stages an official row already in the catalog while another marketplace still scans', async () => {
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementationOnce(() => new Promise(() => {}));
    catalog({ scanning: true });
    await setUpNotifyWhenNeeded(5);
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it('recognizes the official source regardless of letter case', async () => {
    catalog({
      marketplaces: [thirdParty, { id: official.id, name: 'Mine', source: 'https://github.com/Lucidos-Dev/Plugins' }],
    });
    await setUpNotifyWhenNeeded();
    expect(api.addPluginMarketplace).not.toHaveBeenCalled();
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it('registers the canonical source when an entry spells the GitHub host differently', async () => {
    catalog({
      marketplaces: [thirdParty, { id: 'generic', name: 'Generic', source: 'https://GitHub.com/lucidos-dev/plugins' }],
      plugins: [imitation],
    });
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementation(async () => catalog());
    await setUpNotifyWhenNeeded();
    expect(api.addPluginMarketplace).toHaveBeenCalledExactlyOnceWith(official.source, official.name);
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it('reports a current scan timeout rather than an older scan error', async () => {
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementationOnce(() => new Promise(() => {}));
    catalog({
      scanning: true,
      plugins: [imitation],
      errors: [{ marketplace_id: official.id, marketplace_name: official.name, source: official.source, error: 'old failure' }],
    });
    await setUpNotifyWhenNeeded(5);
    const messages = toasts.value.map((toast) => toast.message);
    expect(messages).toEqual(expect.arrayContaining([expect.stringContaining('timed out')]));
    expect(messages).not.toEqual(expect.arrayContaining([expect.stringContaining('old failure')]));
  });

  it('tells the user when saving a decline fails', async () => {
    api.setPreference.mockRejectedValue(new Error('offline'));
    const pending = offerNotifyWhenNeeded();
    await answer(false);
    await pending;
    expect(toasts.value.map((toast) => toast.message)).toEqual(
      expect.arrayContaining([expect.stringContaining('Could not save "No thanks"')]),
    );
  });

  it('tells the user a Set up click arrived while setup is already running', async () => {
    const pending = offerNotifyWhenNeeded();
    await vi.waitFor(() => expect(confirmState.value.visible).toBe(true));
    await setUpNotifyWhenNeeded();
    expect(toasts.value.map((toast) => toast.message)).toEqual(
      expect.arrayContaining([expect.stringContaining('already running')]),
    );
    settleConfirm(false);
    await pending;
  });

  it('updates installedPlugins when Set up finds the plugin already installed', async () => {
    installedPlugins.value = { status: 'failed', error: 'offline' };
    api.fetchInstalledPlugins.mockResolvedValue({ plugins: [imitation] });
    await setUpNotifyWhenNeeded();
    expect(installedPlugins.value).toEqual({ status: 'loaded', data: [imitation] });
    expect(api.stagePluginInstall).not.toHaveBeenCalled();
  });

  it('stages only the official row and does not confirm the install', async () => {
    const pending = offerNotifyWhenNeeded();
    await answer(true);
    await pending;
    expect(api.addPluginMarketplace).not.toHaveBeenCalled();
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
    expect(panelOverlay.value).toMatchObject({ type: 'form', form: { type: 'plugin-install' } });
    expect(api.confirmPluginInstall).not.toHaveBeenCalled();
    expect(api.setPreference).not.toHaveBeenCalled();
  });

  it('sets up from Settings after a decline and scans after registration', async () => {
    api.getPreferences.mockResolvedValue({ preferences: { notify_when_needed_offer: 'declined' } });
    catalog({ marketplaces: [thirdParty], plugins: [imitation] });
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementation(async () => {
      expect(api.addPluginMarketplace).toHaveBeenCalledExactlyOnceWith(official.source, official.name);
      expect(api.stagePluginInstall).not.toHaveBeenCalled();
      catalog();
    });
    await setUpNotifyWhenNeeded();
    expect(confirmState.value.visible).toBe(false);
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
    expect(api.setPreference).not.toHaveBeenCalled();
  });

  it('discloses missing marketplace registration before it writes anything', async () => {
    catalog({ marketplaces: [thirdParty], plugins: [imitation] });
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementation(async () => catalog());
    const pending = offerNotifyWhenNeeded();
    await vi.waitFor(() => expect(confirmState.value.visible).toBe(true));
    expect(confirmState.value.details?.groups[0].items).toContain('Add the official Lucidos marketplace');
    expect(api.addPluginMarketplace).not.toHaveBeenCalled();
    settleConfirm(true);
    await pending;
    expect(api.addPluginMarketplace).toHaveBeenCalledExactlyOnceWith(official.source, official.name);
    expect(api.stagePluginInstall).toHaveBeenCalledExactlyOnceWith(plugin.source);
  });

  it.each<[string, Partial<MarketplaceCatalog>, string]>([
    ['scan failure', { plugins: [imitation], errors: [{ marketplace_id: official.id, marketplace_name: official.name, source: official.source, error: 'GitHub unreachable' }] }, 'GitHub unreachable'],
    ['missing official row', { plugins: [imitation] }, 'not found in the official marketplace'],
    ['incompatible version', { plugins: [{ ...plugin, engine_compatible: false, engine_incompatible_reason: 'Lucidos version too old' }] }, 'Lucidos version too old'],
  ])('names %s without recording a decline', async (_, result, reason) => {
    vi.mocked(rescanPluginCatalogAndSettle).mockImplementation(async () => catalog(result));
    const pending = offerNotifyWhenNeeded();
    await answer(true);
    await pending;
    expect(api.setPreference).not.toHaveBeenCalled();
    expect(api.stagePluginInstall).not.toHaveBeenCalled();
    const messages = toasts.value.map((toast) => toast.message);
    expect(messages).toEqual(expect.arrayContaining([expect.stringContaining(reason)]));
    expect(messages).toEqual(
      expect.arrayContaining([expect.stringContaining('Settings → Appearance & Behavior → Notifications')]),
    );
  });
});
