import { runTimeout } from '../workspaceRun';
import { workspaceState } from '../workspaceState';
import { PREF_NOTIFY_WHEN_NEEDED_OFFER } from '@lucidos/preference-catalog';
import { addPluginMarketplace, getPreferences, setPreference } from '../../api/client';
import { errorDetail } from '../../utils/errorDetail';
import {
  confirmState,
  ensureAskDialogsReady,
  installedPlugins,
  marketplaceCatalog,
  showConfirm,
  showToast,
  triggers,
} from '../store';
import type { MarketplaceCatalog } from '../types';
import { installMarketplacePlugin } from './plugin-install';
import { loadPluginCatalog, OFFICIAL_MARKETPLACE, rescanPluginCatalogAndSettle } from './plugin-marketplaces';
import { loadInstalledPlugins } from './plugins';
import { loadTriggers } from './triggers';

export const NOTIFY_WHEN_NEEDED_ID = 'notify-when-needed';
const offerKey = PREF_NOTIFY_WHEN_NEEDED_OFFER.key;
const declined = PREF_NOTIFY_WHEN_NEEDED_OFFER.values[0];
const SCAN_SETTLE_TIMEOUT_MS = 30_000;

function showSetupError(error: unknown): void {
  showToast(
    `Could not set up Notify When Needed: ${errorDetail(error)}. Retry from Settings → Appearance & Behavior → Notifications.`,
    'error',
  );
}

async function pluginIsInstalled(): Promise<boolean> {
  await loadInstalledPlugins();
  const state = installedPlugins.peek();
  if (state.status !== 'loaded') {
    throw new Error(state.status === 'failed' ? state.error : 'Installed plugins are not available');
  }
  return state.data.some((plugin) => plugin.id === NOTIFY_WHEN_NEEDED_ID);
}

function readCatalog() {
  const catalog = marketplaceCatalog.peek();
  if (catalog.status === 'loaded') return catalog.data;
  throw new Error(catalog.status === 'failed' ? catalog.error : 'Marketplace catalog is not available');
}

const GITHUB_HTTPS_PREFIX = 'https://github.com/';
const GITHUB_SOURCE_PREFIXES = [GITHUB_HTTPS_PREFIX, 'git@github.com:'];
const OFFICIAL_REPO_PATH = OFFICIAL_MARKETPLACE.source.slice(GITHUB_HTTPS_PREFIX.length);

function isOfficialMarketplaceSource(source: string): boolean {
  const trimmed = source.trim().replace(/\/+$/, '').replace(/\.git$/i, '');
  return GITHUB_SOURCE_PREFIXES.some((prefix) =>
    trimmed.startsWith(prefix) && trimmed.slice(prefix.length).toLowerCase() === OFFICIAL_REPO_PATH);
}

function officialMarketplace(catalog: MarketplaceCatalog) {
  return catalog.marketplaces.find((marketplace) => isOfficialMarketplaceSource(marketplace.source));
}

async function rescanWithDeadline(timeoutMs = SCAN_SETTLE_TIMEOUT_MS): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<'timed-out'>((resolve) => {
    timer = runTimeout(() => resolve('timed-out'), timeoutMs);
  });
  try {
    const outcome = await Promise.race([rescanPluginCatalogAndSettle(), deadline]);
    if (outcome === 'timed-out') await loadPluginCatalog(true);
  } finally {
    clearTimeout(timer);
  }
}

async function stageSetup(mayRegister: boolean, scanTimeoutMs = SCAN_SETTLE_TIMEOUT_MS): Promise<void> {
  showToast('Setting up Notify When Needed…');
  if (mayRegister && !officialMarketplace(readCatalog())) {
    await addPluginMarketplace(OFFICIAL_MARKETPLACE.source, OFFICIAL_MARKETPLACE.name);
  }
  await rescanWithDeadline(scanTimeoutMs);
  let catalog = readCatalog();
  let marketplace = officialMarketplace(catalog);
  let plugin = catalog.plugins.find((row) => row.marketplace_id === marketplace?.id && row.id === NOTIFY_WHEN_NEEDED_ID);
  const marketplaceId = marketplace?.id;
  const marketplaceUnscanned = marketplaceId !== undefined
    && !catalog.plugins.some((row) => row.marketplace_id === marketplaceId)
    && !catalog.errors.some((error) => error.marketplace_id === marketplaceId)
    && !catalog.scan_error
    && !catalog.scanning;
  if (!plugin && marketplaceUnscanned) {
    await rescanWithDeadline(scanTimeoutMs);
    catalog = readCatalog();
    marketplace = officialMarketplace(catalog);
    plugin = catalog.plugins.find((row) => row.marketplace_id === marketplace?.id && row.id === NOTIFY_WHEN_NEEDED_ID);
  }
  if (!plugin) {
    const scanError = catalog.errors.find((error) => error.marketplace_id === marketplace?.id)?.error
      ?? catalog.scan_error;
    if (catalog.scanning) throw new Error('Marketplace scan timed out');
    if (scanError) throw new Error(scanError);
    throw new Error('Notify When Needed was not found in the official marketplace');
  }
  if (!plugin.engine_compatible) throw new Error(plugin.engine_incompatible_reason || 'This version of Lucidos is incompatible');
  await installMarketplacePlugin(plugin, showSetupError);
}

async function hasQuestionTrigger(): Promise<boolean> {
  await loadTriggers();
  const state = triggers.peek();
  if (state.status !== 'loaded') {
    throw new Error(state.status === 'failed' ? state.error : 'Triggers are not available');
  }
  return state.data.some((trigger) => trigger.on?.some((on) => on.event_type === 'UserQuestionAsked'));
}

async function recordDecline(): Promise<void> {
  try {
    await setPreference(offerKey, declined);
  } catch (error) {
    showToast(`Could not save "No thanks" for Notify When Needed: ${errorDetail(error)}`, 'error');
  }
}

const setupInFlight = workspaceState(() => false);

async function runSetup(fromOffer: boolean, scanTimeoutMs = SCAN_SETTLE_TIMEOUT_MS): Promise<void> {
  if (setupInFlight.current) {
    if (!fromOffer) showToast('Notify When Needed setup is already running. Try again when it finishes.', 'info');
    return;
  }
  setupInFlight.current = true;
  let userAccepted = !fromOffer;
  try {
    if (await pluginIsInstalled()) return;
    if (fromOffer) {
      const { preferences } = await getPreferences();
      if (preferences[offerKey] === declined || await hasQuestionTrigger()) return;
    }
    await loadPluginCatalog(true);
    const needsRegistration = !officialMarketplace(readCatalog());
    if (fromOffer) {
      const items = ['Install Notify When Needed'];
      if (needsRegistration) items.unshift('Add the official Lucidos marketplace');
      await ensureAskDialogsReady();
      if (confirmState.peek().visible) return;
      let dismissed = false;
      const accepted = await showConfirm(
        'Turning on push sends nothing by itself. Notify When Needed pushes when an agent asks you something, asks permission, or stops on an error.',
        'Set it up',
        {
          variant: 'default',
          title: 'Get a push when an agent needs you?',
          cancelLabel: 'No thanks',
          details: { groups: [{ header: 'This will', items }] },
          onDismiss: () => { dismissed = true; },
        },
      );
      if (!accepted) {
        if (dismissed) await recordDecline();
        return;
      }
      userAccepted = true;
    }
    await stageSetup(needsRegistration, scanTimeoutMs);
  } catch (error) {
    if (userAccepted) showSetupError(error);
  } finally {
    setupInFlight.current = false;
  }
}

export function offerNotifyWhenNeeded(scanTimeoutMs?: number): Promise<void> {
  return runSetup(true, scanTimeoutMs);
}

export function setUpNotifyWhenNeeded(scanTimeoutMs?: number): Promise<void> {
  return runSetup(false, scanTimeoutMs);
}
