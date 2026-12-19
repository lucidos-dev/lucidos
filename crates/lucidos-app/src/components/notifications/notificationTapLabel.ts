import type { NavigateUi } from '@lucidos/sdk';
import { CHANGE_JUDGE_MODEL_LABEL, COMMAND_JUDGE_SETTINGS } from '../../utils/commandJudgeSettings';

export function isCommandJudgeSettingsTap(to: NavigateUi | null): boolean {
  return to?.target === COMMAND_JUDGE_SETTINGS.target
    && to.settings_view === COMMAND_JUDGE_SETTINGS.settings_view
    && to.fragment === COMMAND_JUDGE_SETTINGS.fragment;
}

export function navigateTapLabel(to: NavigateUi): string {
  switch (to.target) {
    case 'dashboard':
      return 'Open dashboard';
    case 'changes':
      return 'View changes';
    case 'files':
      return 'View files';
    case 'apps':
      return 'View apps';
    case 'app-store':
      return 'Open Plugins';
    case 'triggers':
      return 'View triggers';
    case 'thread-queue':
      return 'View thread queue';
    case 'notifications':
      return 'View notifications';
    case 'settings':
      return isCommandJudgeSettingsTap(to) ? CHANGE_JUDGE_MODEL_LABEL : 'Open settings';
    case 'app':
      return 'Open app';
    case 'file':
      return 'Open file';
    case 'trigger':
      return 'Open trigger';
    case 'thread':
      return 'Open thread';
    case 'new-app':
      return 'New app';
    case 'new-trigger':
      return 'New trigger';
    case 'new-chat':
      return 'New chat';
    case 'url':
      return 'Open link';
  }
  return 'Open';
}
