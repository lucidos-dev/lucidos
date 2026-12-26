import { expect, it, vi } from 'vitest';
import { repairGapState } from './eventGap';
import { Reactions, refreshReactions } from './reactions';
import { getReactions, postReaction } from '../api/client/reactions';
import { showToast } from './store';

vi.mock('../api/client/reactions', () => ({ getReactions: vi.fn(), postReaction: vi.fn() }));
vi.mock('./store', () => ({ showToast: vi.fn() }));

const target = { side: 'message', turn_event_id: 'start' } as const;
const own = { target, emoji: '👍', label: 'Reader', mine: true, created: '2026-01-01T12:00:00Z', reaction_event_ids: ['id'] };

it('refreshes ownership on user changes and missed frames without changing the transcript', async () => {
  const store = new Reactions('thread');
  const get = vi.mocked(getReactions);
  get.mockResolvedValueOnce([own]);
  const close = store.watch();
  try {
    await vi.waitFor(() => expect(store.forTarget(target)).toEqual([own]));
    get.mockResolvedValueOnce([{ ...own, mine: false }]);
    refreshReactions();
    await vi.waitFor(() => expect(store.forTarget(target)[0].mine).toBe(false));
    get.mockResolvedValueOnce([own]);
    repairGapState();
    await vi.waitFor(() => expect(store.forTarget(target)).toEqual([own]));
    get.mockResolvedValueOnce([]);
    refreshReactions('thread');
    await vi.waitFor(() => expect(store.forTarget(target)).toEqual([]));
  } finally { close(); }
});

it('rolls back only the failed operation and explains the failure', async () => {
  const store = new Reactions('thread');
  vi.mocked(getReactions).mockResolvedValue([own]);
  await store.reload();
  vi.mocked(postReaction).mockRejectedValue(new Error('offline'));
  const adding = store.add(target, '❤️');
  expect(store.forTarget(target).map(r => r.emoji)).toEqual(['👍', '❤️']);
  const removing = store.remove(own);
  expect(store.forTarget(target).map(r => r.emoji)).toEqual(['❤️']);
  await Promise.all([adding, removing]);
  expect(store.forTarget(target)).toEqual([own]);
  expect(showToast).toHaveBeenCalledWith("Couldn't add the reaction. Try again.", 'error');
  expect(showToast).toHaveBeenCalledWith("Couldn't remove the reaction. Try again.", 'error');
});
