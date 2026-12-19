import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { WorkspaceStatus } from '../../api/client/control';

vi.mock('../../api/client/control', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client/control')>()),
  retryWorkspaceRelocation: vi.fn(),
}));

import { retryWorkspaceRelocation } from '../../api/client/control';
import { dismissToast, toasts } from '../store';
import { syncRelocationCards } from './workspace-relocation';

function row(over: Partial<WorkspaceStatus>): WorkspaceStatus {
  return {
    id: 'notes',
    name: 'Notes',
    port: 5199,
    health: 'unhealthy',
    autostart: false,
    last_error: 'not started',
    relocation_pending: true,
    relocation_skipped: 'disk is full',
    ...over,
  };
}

const KEY = 'workspace-relocation:notes';
const card = () => toasts.value.find((t) => t.key === KEY);

describe('workspace relocation card', () => {
  beforeEach(() => {
    syncRelocationCards([]);
    toasts.value = [];
    vi.mocked(retryWorkspaceRelocation).mockReset();
  });

  it('shows a warning naming the workspace, the reason and Retry move', () => {
    syncRelocationCards([row({})]);
    expect(card()).toMatchObject({
      type: 'warning',
      message: 'Workspace "Notes" could not move: disk is full',
      persistent: true,
    });
    expect(card()?.action?.label).toBe('Retry move');
  });

  it('shows nothing for a running workspace that moves on its next restart', () => {
    syncRelocationCards([row({ health: 'healthy', last_error: undefined, relocation_skipped: 'a workspace engine is running' })]);
    expect(card()).toBeUndefined();
  });

  it('stays dismissed until the reason changes, and goes once the move happens', () => {
    syncRelocationCards([row({})]);
    dismissToast(KEY);
    syncRelocationCards([row({})]);
    expect(card()).toBeUndefined();
    syncRelocationCards([row({ relocation_skipped: 'peer registrations are unreadable' })]);
    expect(card()?.message).toContain('peer registrations are unreadable');
    syncRelocationCards([row({ relocation_pending: false, relocation_skipped: undefined })]);
    expect(card()).toBeUndefined();
  });

  it('retries the move from its action and reports a failed retry', async () => {
    vi.mocked(retryWorkspaceRelocation).mockRejectedValue(new Error('disk is full'));
    syncRelocationCards([row({})]);
    card()?.action?.onClick();
    expect(card()?.spinning).toBe(true);
    await vi.waitFor(() => expect(card()?.spinning).toBe(false));
    expect(retryWorkspaceRelocation).toHaveBeenCalledWith('notes');
    expect(toasts.value.some((t) => t.type === 'error' && t.message.includes('"Notes" still could not move'))).toBe(true);
  });

  it('keeps a newer reason that arrives while a retry runs', async () => {
    let fail: (e: Error) => void = () => {};
    vi.mocked(retryWorkspaceRelocation).mockReturnValue(new Promise((_, reject) => { fail = reject; }));
    syncRelocationCards([row({})]);
    card()?.action?.onClick();
    syncRelocationCards([row({ relocation_skipped: 'peer registrations are unreadable' })]);
    fail(new Error('peer registrations are unreadable'));
    await vi.waitFor(() => expect(card()?.spinning).toBe(false));
    expect(card()?.message).toBe('Workspace "Notes" could not move: peer registrations are unreadable');
  });
});
