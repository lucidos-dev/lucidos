import { expect, it } from 'vitest';
import { appUpdateDialogState, appUpdateNarration } from './progressDialogCopy';

it('bounds shared download progress when the response undercounts the body', () => {
  const frame = { phase: 'downloading', version: '1.2.3', downloaded: 200, total: 100 } as const;
  expect(appUpdateNarration(frame).progress).toBe(1);
  expect(appUpdateDialogState(frame, null).progress).toBe(1);
});
