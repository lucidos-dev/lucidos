import { COMMAND_JUDGE_SETTINGS } from '../../utils/commandJudgeSettings';
import { OPEN_APP_KEY, OPEN_FILE_PREVIEW_KEY, removeWindowItem, writeWindowItem } from '../../utils/windowStorage';
import {
  activeMenuItem,
  oauthConnectPrefill,
  panelOverlay,
  settingsSubview,
  settingsScrollTarget,
  whatsNewTargetRelease,
} from '../store';
import { settingsViewKey } from '../../components/layout/contentViewKey';
import { credentialAnchor } from '../../components/credentials/credentialAnchor';
import { ladderAnchor } from '../../components/settings/intelligenceLadder';
import type { LadderSurface } from '../../api/types';
import { resetContentScroll } from '../savedScroll';
import type { PanelOverlay } from '../store';
import { revealContentPane } from './pane';
import type { SettingsSubview } from '../store';
import type { MenuItem } from '../types';
import { loadCredentials } from './credentials';
import { loadDevices } from './devices';
import { refreshActiveNotificationsTab } from './notifications';
import { loadApps } from './apps';
import { pushNavState } from './navigation';
import { providerAnchor } from '../modelProviders';
import { ensureArtifactsLoaded } from './artifacts';
import { lazyModule } from '../../utils/lazyComponent';

const reads = lazyModule(() => import('./menuReads'));

async function readMenuData(key: keyof typeof import('./menuReads')): Promise<void> {
  if (!reads.isLoaded() && !await reads.preload()) return;
  await reads.get()[key]();
}

export function setActiveMenu(item: MenuItem, overlay: PanelOverlay = null) {
  settingsSubview.value = 'main';

  panelOverlay.value = overlay;
  if (overlay?.type !== 'file-preview') removeWindowItem(OPEN_FILE_PREVIEW_KEY);
  if (overlay?.type !== 'app-ui') removeWindowItem(OPEN_APP_KEY);

  activeMenuItem.value = item;
  writeWindowItem('lucidos-active-menu-item', item);
}

export function switchMenuItem(item: MenuItem) {
  setActiveMenu(item);

  if (item === 'files') ensureArtifactsLoaded();
  if (item === 'changes') void readMenuData('ensureChangesHistoryLoaded');
  if (item === 'apps') void loadApps();
  if (item === 'plugins') void readMenuData('loadInstalledPlugins');
  if (item === 'triggers') void readMenuData('loadTriggers');
  if (item === 'notifications') void refreshActiveNotificationsTab();

  pushNavState();
  revealContentPane();
}

export function openSettingsSubview(key: Exclude<SettingsSubview, 'main'>) {
  setActiveMenu('settings');
  settingsSubview.value = key;
  if (key === 'accounts') void loadCredentials();
  if (key === 'devices') void loadDevices();
  if (key === 'environment-variables') void readMenuData('loadEnvironmentVariables');
  if (key === 'marketplaces') void readMenuData('loadPluginCatalog');
  pushNavState();
  revealContentPane();
}

export function landOnAccountsWithOverlay(overlay: PanelOverlay): void {
  setActiveMenu('settings', overlay);
  settingsSubview.value = 'accounts';
  void loadCredentials();
  revealContentPane();
}

export function openPiSettings(): void {
  settingsScrollTarget.value = 'coding-agents:pi';
  openSettingsSubview('coding-agents');
}

export function openCopilotSettings(): void {
  settingsScrollTarget.value = 'coding-agents:copilot';
  openSettingsSubview('coding-agents');
}

export function openProviderSettings(): void {
  openSettingsSubview('providers');
}

export function openProviderBlock(provider: string): void {
  settingsScrollTarget.value = providerAnchor(provider);
  openSettingsSubview('providers');
}

export function openCodingAgentAutoAnswerSettings(): void {
  settingsScrollTarget.value = 'permissions:coding-agent-auto-answer';
  openSettingsSubview('permissions');
}

export function openMaintenanceSettings(): void {
  settingsScrollTarget.value = 'system:maintenance';
  openSettingsSubview('system-overview');
}

export function openCommandJudgeModelSettings(): void {
  settingsScrollTarget.value = COMMAND_JUDGE_SETTINGS.fragment;
  openSettingsSubview(COMMAND_JUDGE_SETTINGS.settings_view);
}

export function openAgentSandboxSettings(): void {
  settingsScrollTarget.value = 'agent-sandbox';
  openSettingsSubview('permissions');
}

export function openFreeProviderSettings(): void {
  openProviderBlock('opencode-free');
}

export function openCaptureContextSetting(): void {
  settingsScrollTarget.value = 'debugging:capture-context';
  openSettingsSubview('debugging');
}

export function openCacheCardsSetting(): void {
  settingsScrollTarget.value = 'models:cache-cards';
  openSettingsSubview('models');
}

export function openCacheKeepAliveSetting(): void {
  settingsScrollTarget.value = 'models:cache-keep-alive';
  openSettingsSubview('models');
}

export function openBackupSettings(): void {
  openSettingsSubview('backup');
}

export function openWebhookSettings(): void {
  openSettingsSubview('webhooks');
}

export function openWhatsNew(release?: string | null): void {
  whatsNewTargetRelease.value = release ?? null;
  if (release) resetContentScroll(settingsViewKey('whats-new'));
  openSettingsSubview('whats-new');
}

export function openConnectedAccountsSettings(provider?: string, scopes?: string): void {
  oauthConnectPrefill.value = provider ? { provider, scopes } : null;
  settingsScrollTarget.value = 'accounts:connected';
  openSettingsSubview('accounts');
}

export function openCredentialSettings(credentialId: string): void {
  settingsScrollTarget.value = credentialAnchor(credentialId);
  openSettingsSubview('accounts');
}

export function openIntelligenceLadder(surface: LadderSurface): void {
  settingsScrollTarget.value = ladderAnchor(surface);
  openSettingsSubview('intelligence');
}
