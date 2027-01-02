import { beforeEach, describe, expect, it, vi } from 'vitest';
import { repairGapState } from './eventGap';
import { Reactions, refreshReactions, type ReactionPlace } from './reactions';
import { getReactions, postReaction } from '../api/client/reactions';
import { showToast } from './store';

vi.mock('../api/client/reactions', () => ({ getReactions: vi.fn(), postReaction: vi.fn() }));
vi.mock('./store', () => ({ showToast: vi.fn() }));

let onScreen = true;
beforeEach(() => { onScreen = true; });

const target = { side: 'message', turn_event_id: 'start' } as const;
const place = { target, replyIds: [], strays: [] };
const own = { target, emoji: '👍', reactor: 0, label: 'Reader', mine: true, created: '2026-01-01T12:00:00Z', reaction_event_ids: ['id'] };

it('refreshes ownership on user changes and missed frames without changing the transcript', async () => {
  const store = new Reactions('thread', () => onScreen);
  const get = vi.mocked(getReactions);
  get.mockResolvedValueOnce([own]);
  const close = store.watch();
  try {
    await vi.waitFor(() => expect(store.at(place)).toEqual([own]));
    get.mockResolvedValueOnce([{ ...own, mine: false }]);
    refreshReactions();
    await vi.waitFor(() => expect(store.at(place)[0].mine).toBe(false));
    get.mockResolvedValueOnce([own]);
    repairGapState();
    await vi.waitFor(() => expect(store.at(place)).toEqual([own]));
    get.mockResolvedValueOnce([]);
    refreshReactions('thread');
    await vi.waitFor(() => expect(store.at(place)).toEqual([]));
  } finally { close(); }
});

it('rolls back only the failed operation and explains the failure', async () => {
  const store = new Reactions('thread', () => onScreen);
  vi.mocked(getReactions).mockResolvedValue([own]);
  await store.reload();
  vi.mocked(postReaction).mockRejectedValue(new Error('offline'));
  const adding = store.add(place, '❤️');
  expect(store.at(place).map(r => r.emoji)).toEqual(['👍', '❤️']);
  const removing = store.remove(own);
  expect(store.at(place).map(r => r.emoji)).toEqual(['❤️']);
  await Promise.all([adding, removing]);
  expect(store.at(place)).toEqual([own]);
  expect(showToast).toHaveBeenCalledWith("Couldn't add the reaction. Try again.", 'error');
  expect(showToast).toHaveBeenCalledWith("Couldn't remove the reaction. Try again.", 'error');
});

it('names the reply text the reaction answers', async () => {
  vi.mocked(getReactions).mockResolvedValue([]);
  vi.mocked(postReaction).mockResolvedValue();
  const reply = { side: 'reply', turn_event_id: 'start' } as const;
  await new Reactions('thread', () => onScreen).add({ target: reply, replyIds: ['earlier', 'text'], strays: [] }, '👍');
  expect(postReaction).toHaveBeenLastCalledWith('thread', expect.objectContaining({ target: reply, reply_event_id: 'text' }));
});

it('finds a named reaction by its text, whichever event the turn was opened from', async () => {
  const named = { ...own, target: { side: 'reply', turn_event_id: 'start' } as const, reply_event_id: 'text' };
  const store = new Reactions('thread', () => onScreen);
  vi.mocked(getReactions).mockResolvedValue([named]);
  await store.reload();
  const from = { side: 'reply', turn_event_id: 'mid-turn' } as const;
  expect(store.at({ target: from, replyIds: ['text'], strays: [] })).toEqual([named]);
  expect(store.at({ target: named.target, replyIds: ['other'], strays: [] })).toEqual([]);
});

describe('what makes a sound and a pulse', () => {
  const agent = { ...own, emoji: '🚀', reactor: 1, label: 'Agent', mine: false, reaction_event_ids: ['agent-1'] };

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
    expect(store.pulseOf(place, '🚀')).toBeUndefined();
  });

  it('announces a live reaction from someone else once', async () => {
    const { store, heard, land } = await opened([]);
    land([agent]);
    await store.reload('agent-1');
    expect(heard).toEqual(['arrival']);
    expect(store.pulseOf(place, '🚀')).toBeDefined();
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
    expect(store.pulseOf(place, '🚀')).toBeUndefined();
  });

  it('drops an arrival that lands off screen while its read is still out on return', async () => {
    const { store, heard, land } = await opened([]);
    onScreen = false;
    land([agent]);
    const reading = store.reload('agent-1');
    onScreen = true;
    await reading;
    expect(heard).toEqual([]);
    expect(store.pulseOf(place, '🚀')).toBeUndefined();
  });

  it('never replays the viewer\'s own reaction when its event comes back', async () => {
    const { store, heard, land } = await opened([]);
    vi.mocked(getReactions).mockResolvedValue([own]);
    await store.add(place, '👍');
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
    const adding = store.add(place, '👍');
    await vi.waitFor(() => expect(getReactions).toHaveBeenCalledTimes(2));
    const overtaking = store.reload('id');
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(store.at(place).map(row => row.emoji)).toEqual(['👍']);
    answer([own]);
    await Promise.all([adding, overtaking]);
    expect(store.at(place)).toEqual([own]);
  });

  it('says nothing when the picker names a reaction the viewer already has', async () => {
    const { store, heard } = await opened([own]);
    expect(await store.add(place, '👍')).toBe(true);
    expect(heard).toEqual([]);
    expect(postReaction).not.toHaveBeenCalled();
  });
});

describe('toggling', () => {
  it('removes only the viewer\'s own reaction, and ignores a tap while it saves', async () => {
    const other = { ...own, reactor: 1, label: 'Agent', mine: false, reaction_event_ids: ['agent-1'] };
    const store = new Reactions('thread', () => onScreen);
    vi.mocked(getReactions).mockReset().mockResolvedValue([own, other]);
    await store.reload();
    let saved: () => void = () => {};
    vi.mocked(postReaction).mockReset().mockImplementation(() => new Promise(resolve => { saved = resolve; }));
    store.toggle(place, '👍');
    store.toggle(place, '👍');
    expect(postReaction).toHaveBeenCalledTimes(1);
    expect(postReaction).toHaveBeenCalledWith('thread', { reaction_event_ids: ['id'] });
    expect(store.at(place)).toEqual([other]);
    vi.mocked(getReactions).mockResolvedValue([other]);
    saved();
    await vi.waitFor(() => {
      store.toggle(place, '👍');
      expect(postReaction).toHaveBeenCalledTimes(2);
    });
    store.toggle(place, '👍');
    expect(postReaction).toHaveBeenCalledTimes(2);
    expect(postReaction).toHaveBeenLastCalledWith('thread', expect.objectContaining({ emoji: '👍', target }));
    saved();
  });
});

describe('two messages in one turn', () => {
  const reply = { side: 'reply', turn_event_id: 'start' } as const;
  const first = { target: reply, replyIds: ['a1', 'a2'], strays: null };
  const last = { target: reply, replyIds: ['b1'], strays: ['completion'] };
  const on = (reply_event_id: string | undefined, id: string, extra = {}) =>
    ({ ...own, target: reply, reply_event_id, reaction_event_ids: [id], ...extra });

  async function opened(...rows: ReturnType<typeof on>[]) {
    const store = new Reactions('thread', () => onScreen);
    vi.mocked(getReactions).mockReset().mockResolvedValue(rows);
    vi.mocked(postReaction).mockReset().mockResolvedValue();
    await store.reload();
    return store;
  }
  const idsAt = (store: Reactions, where: ReactionPlace) => store.at(where).map(row => row.reaction_event_ids);

  it('keeps a named reaction on the message that holds its text, and an unnamed one on the last', async () => {
    const store = await opened(on('a1', 'x'), on(undefined, 'old', { emoji: '🎉' }));
    expect(idsAt(store, first)).toEqual([['x']]);
    expect(idsAt(store, last)).toEqual([['old']]);
  });

  it('puts a reaction naming a completion the turn does not draw on the last message', async () => {
    const store = await opened(on('completion', 'stray'));
    expect(idsAt(store, first)).toEqual([]);
    expect(idsAt(store, last)).toEqual([['stray']]);
  });

  it('finds a named undrawn completion whichever event the reaction was anchored to', async () => {
    const store = await opened(on('completion', 'card', { target: { side: 'reply', turn_event_id: 'mid-turn-card' } }));
    expect(idsAt(store, last)).toEqual([['card']]);
  });

  it('leaves a reaction on a message out of view off the last message', async () => {
    const store = await opened(on('hidden', 'elsewhere'));
    expect(idsAt(store, last)).toEqual([]);
  });

  it('adds and removes on one message without touching the other', async () => {
    const store = await opened(on('a1', 'x'));
    store.toggle(last, '👍');
    expect(postReaction).toHaveBeenLastCalledWith('thread', expect.objectContaining({ emoji: '👍', reply_event_id: 'b1' }));
    expect(store.pulseOf(last, '👍')).toBeDefined();
    expect(store.pulseOf(first, '👍')).toBeUndefined();
    store.toggle(first, '👍');
    expect(postReaction).toHaveBeenLastCalledWith('thread', { reaction_event_ids: ['x'] });
    expect(idsAt(store, first)).toEqual([]);
    expect(idsAt(store, last)).toEqual([[]]);
  });

  it.each([true, false])('counts one person once when their devices named different texts (mine: %s)', async (mine) => {
    const store = await opened(on('a1', 'x', { mine }), on('a2', 'y', { mine }), on('a2', 'z', { mine: false, reactor: 1 }));
    expect(idsAt(store, first)).toEqual([['x', 'y'], ['z']]);
  });

  it('removes all of one person\'s matching emojis with one tap', async () => {
    const store = await opened(on('a1', 'x'), on('a2', 'y'));
    store.toggle(first, '👍');
    expect(postReaction).toHaveBeenCalledWith('thread', { reaction_event_ids: ['x', 'y'] });
    expect(store.at(first)).toEqual([]);
  });
});
