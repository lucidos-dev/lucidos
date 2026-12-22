import type { SettingsSubview } from '../../store/store';
import type { PanelRefreshAction } from '../../store/panelRefresh';
import { loadPreferences } from '../../store/actions/preferences';
import { loadChatModels } from '../../store/actions/models';
import { loadCredentials } from '../../store/actions/credentials';
import { loadRawCredentialGrants } from '../../store/actions/rawCredentialGrants';
import { loadResponseStyles } from '../../store/actions/responseStyles';
import { loadThemeGallery } from '../../store/actions/themes';
import { loadDevices } from '../../store/actions/devices';
import { loadPairedDevices } from '../../store/actions/pairedDevices';
import { loadGatewayUsers } from '../../store/actions/gatewayUsers';
import { loadRemoteGatewayUsers, reloadRemoteGatewayLists } from '../../store/actions/remoteGatewayManage';
import { settingsGateway } from '../../store/actions/settingsGateway';
import { REMOTE_GATEWAY, WORKSPACE_ID } from '../../utils/basePath';
import { loadOAuthAccounts } from '../../store/actions/oauth';
import { refreshRepositories } from '../../store/actions/repositoriesLoader';
import { loadDiagnosticFaults } from '../../store/diagnostics';

export const SETTINGS_SECTION_REFRESH: Partial<Record<SettingsSubview, PanelRefreshAction>> = {
  debugging: loadDiagnosticFaults,
  models: () => Promise.all([
    loadPreferences(),
    loadChatModels(),
    loadCredentials(),
    loadResponseStyles(),
  ]),
  appearance: () => Promise.all([
    loadPreferences(),
    loadThemeGallery(),
  ]),
  devices: () => {
    const gateway = settingsGateway.value;
    if (gateway === REMOTE_GATEWAY) {
      if (gateway !== null) return Promise.all([
        loadDevices(),
        loadRemoteGatewayUsers(gateway),
      ]);
      if (WORKSPACE_ID !== null) return Promise.all([
        loadDevices(),
        loadGatewayUsers(),
      ]);
      return loadDevices();
    }
    if (gateway === null) return Promise.all([
      loadPairedDevices(),
      loadGatewayUsers(),
    ]);
    return reloadRemoteGatewayLists();
  },
  users: () => Promise.all([
    loadGatewayUsers(),
    reloadRemoteGatewayLists(),
  ]),
  accounts: () => Promise.all([
    loadOAuthAccounts(),
    loadCredentials(),
    loadRawCredentialGrants(),
  ]),
  'coding-agents': () => Promise.all([
    loadPreferences(),
    refreshRepositories(),
  ]),
};
