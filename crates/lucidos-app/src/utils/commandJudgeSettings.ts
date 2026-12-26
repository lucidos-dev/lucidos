import type { NavigateUi } from '@lucidos/sdk';

export const COMMAND_JUDGE_SETTINGS = {
  target: 'settings',
  settings_view: 'models',
  fragment: 'models:command-judge',
} as const satisfies NavigateUi;

export const CHANGE_JUDGE_MODEL_LABEL = 'Change judge model';
