import { beforeEach, describe, expect, it, vi } from 'vitest';
import { repairGapState } from './eventGap';
import { Reactions, refreshReactions } from './reactions';
import { getReactions, postReaction } from '../api/client/reactions';
import { showToast } from './store';

vi.mock('../api/client/reactions', () => ({ getReactions: vi.fn(), postReaction: vi.fn() }));
vi.mock('./store', () => ({ showToast: vi.fn() }));

let onScreen = true;
beforeEach(() => { onScreen = true; });

const target = { side: 'message', turn_event_id: 'start' } as const;
const own = { target, emoji: '👍', label: 'Reader', mine: true, created: '2026-01-01T12:00:00Z', reaction_event_ids: ['id'] };

it('refreshes ownership on user changes and missed frames without changing the transcript', async () => {
  const store = new Reactions('thread', () => onScreen);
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
  const store = new Reactions('thread', () => onScreen);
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

it('names the reply text the reaction answers', async () => {
  vi.mocked(getReactions).mockResolvedValue([]);
  vi.mocked(postReaction).mockResolvedValue();
  const reply = { side: 'reply', turn_event_id: 'start' } as const;
  await new Reactions('thread', () => onScreen).add(reply, '👍', 'text');
  expect(postReaction).toHaveBeenLastCalledWith('thread', expect.objectContaining({ target: reply, reply_event_id: 'text' }));
});

describe('what makes a sound and a pulse', () => {
  const agent = { ...own, emoji: '🚀', label: 'Agent', mine: false, reaction_event_ids: ['agent-1'] };

  async function opened(rows: typeof own[]) {
    const store = new Reactions('thread', () => onScreen);
    vi.mocked(getReactions).mockReset().mockResolvedValueOnce(rows);
    vi.mocked(postReaction).mockReset().mockResolvedValue();
    const heard: string[] = [];
    store.cue.subscribe(cue => { if (cue) heard.push(cue.kind); });
    await store.reload();
    return { store, heard, land: (next: typeof own[]) => vi.mocked(getReactions).mockResolvedValueOnce(next) };
  }

  it('is silent for a first load, even with a live event behind it', async () => {
    const store = new Reactions('thread', () => onScreen);
    const heard = vi.fn();
    store.cue.subscribe(cue => { if (cue) heard(); });
    vi.mocked(getReactions).mockReset().mockResolvedValue([agent]);
    await store.reload('agent-1');
    expect(heard).not.toHaveBeenCalled();
    expect(store.pulseOf(target, '🚀')).toBeUndefined();
  });

  it('announces a live reaction from someone else once', async () => {
    const { store, heard, land } = await opened([]);
    land([agent]);
    await store.reload('agent-1');
    expect(heard).toEqual(['arrival']);
    expect(store.pulseOf(target, '🚀')).toBeDefined();
    land([agent]);
    await store.reload();
    expect(heard).toEqual(['arrival']);
  });

  it('announces a live reaction that another read had already fetched', async () => {
    const { store, heard, land } = await opened([]);
    land([agent]);
    await store.reload();
    expect(heard).toEqual([]);
    land([agent]);
    await store.reload('agent-1');
    expect(heard).toEqual(['arrival']);
  });

  it('is silent for a gap repair and a user mapping refresh', async () => {
    const { store, heard, land } = await opened([own]);
    land([{ ...own, mine: false }, agent]);
    await store.reload();
    expect(heard).toEqual([]);
  });

  it('drops an arrival that lands off screen, then and on return', async () => {
    const { store, heard, land } = await opened([]);
    onScreen = false;
    land([agent]);
    await store.reload('agent-1');
    onScreen = true;
    land([agent]);
    await store.reload();
    expect(heard).toEqual([]);
    expect(store.pulseOf(target, '🚀')).toBeUndefined();
  });

  it('drops an arrival that lands off screen while its read is still out on return', async () => {
    const { store, heard, land } = await opened([]);
    onScreen = false;
    land([agent]);
    const reading = store.reload('agent-1');
    onScreen = true;
    await reading;
    expect(heard).toEqual([]);
    expect(store.pulseOf(target, '🚀')).toBeUndefined();
  });

  it('never replays the viewer\'s own reaction when its event comes back', async () => {
    const { store, heard, land } = await opened([]);
    vi.mocked(getReactions).mockResolvedValue([own]);
    await store.add(target, '👍');
    land([own]);
    await store.reload('id');
    expect(heard).toEqual(['own']);
  });

  it('keeps the viewer\'s pill while a newer read overtakes the one behind the save', async () => {
    const { store } = await opened([]);
    let answer: (rows: typeof own[]) => void = () => {};
    vi.mocked(getReactions)
      .mockResolvedValueOnce([own])
      .mockImplementationOnce(() => new Promise(resolve => { answer = resolve; }));
    vi.mocked(postReaction).mockResolvedValue();
    const adding = store.add(target, '👍');
    await vi.waitFor(() => expect(getReactions).toHaveBeenCalledTimes(2));
    const overtaking = store.reload('id');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(store.forTarget(target).map(row => row.emoji)).toEqual(['👍']);
    answer([own]);
    await Promise.all([adding, overtaking]);
    expect(store.forTarget(target)).toEqual([own]);
  });

  it('says nothing when the picker names a reaction the viewer already has', async () => {
    const { store, heard } = await opened([own]);
    expect(await store.add(target, '👍')).toBe(true);
    expect(heard).toEqual([]);
    expect(postReaction).not.toHaveBeenCalled();
  });
});

describe('toggling', () => {
  it('removes only the viewer\'s own reaction, and ignores a tap while it saves', async () => {
    const other = { ...own, label: 'Agent', mine: false, reaction_event_ids: ['agent-1'] };
    const store = new Reactions('thread', () => onScreen);
    vi.mocked(getReactions).mockReset().mockResolvedValue([own, other]);
    await store.reload();
    let saved: () => void = () => {};
    vi.mocked(postReaction).mockReset().mockImplementation(() => new Promise(resolve => { saved = resolve; }));
    store.toggle(target, '👍');
    store.toggle(target, '👍');
    expect(postReaction).toHaveBeenCalledTimes(1);
    expect(postReaction).toHaveBeenCalledWith('thread', { reaction_event_ids: ['id'] });
    expect(store.forTarget(target)).toEqual([other]);
    vi.mocked(getReactions).mockResolvedValue([other]);
    saved();
    await vi.waitFor(() => {
      store.toggle(target, '👍');
      expect(postReaction).toHaveBeenCalledTimes(2);
    });
    store.toggle(target, '👍');
    expect(postReaction).toHaveBeenCalledTimes(2);
    expect(postReaction).toHaveBeenLastCalledWith('thread', expect.objectContaining({ emoji: '👍', target }));
    saved();
  });
});
