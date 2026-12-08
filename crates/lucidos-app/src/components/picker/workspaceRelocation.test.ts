import { beforeEach, describe, expect, it, vi } from 'vitest';
import { confirmWorkspaceRelocation, reviewWorkspaceRelocation } from '../../api/client/control';
import { showConfirm } from '../../store/store';
import { reviewWorkspaceMove } from './workspaceRelocation';

vi.mock('../../api/client/control', () => ({
  confirmWorkspaceRelocation: vi.fn(),
  reviewWorkspaceRelocation: vi.fn(),
}));
vi.mock('../../store/store', () => ({ showConfirm: vi.fn() }));

const blocked = {
  blocker: 'Claude Code resume could not be verified.',
  confirmation: 'bound-to-this-review',
  threads: [{ thread_id: '11111111-2222-4333-8444-555555555555', title: 'Review notes' }],
};

describe('workspace relocation confirmation', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.mocked(reviewWorkspaceRelocation).mockResolvedValue(blocked);
  });

  it('shows the exact affected threads before submitting consent', async () => {
    vi.mocked(showConfirm).mockResolvedValue(true);
    await expect(reviewWorkspaceMove('notes')).resolves.toBe(true);
    expect(showConfirm).toHaveBeenCalledWith(
      expect.stringContaining('will start fresh'),
      'Move workspace',
      expect.objectContaining({
        variant: 'danger',
        details: expect.objectContaining({
          groups: [{ header: 'Threads that will start fresh', items: ['Review notes'] }],
        }),
      }),
    );
    expect(confirmWorkspaceRelocation).toHaveBeenCalledWith('notes', 'bound-to-this-review');
  });

  it('leaves the workspace untouched when the owner cancels', async () => {
    vi.mocked(showConfirm).mockResolvedValue(false);
    await expect(reviewWorkspaceMove('notes')).resolves.toBe(false);
    expect(confirmWorkspaceRelocation).not.toHaveBeenCalled();
  });
});
