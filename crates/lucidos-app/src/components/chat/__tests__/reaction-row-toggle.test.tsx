// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import * as reactionsApi from '../../../api/client/reactions';
import { handleThreadEvent } from '../../../store/actions/thread-sync';
import { focusedThreadId, mobileView, preferences } from '../../../store/store';
import { motionPreference } from '../../../utils/motion';
import * as reactionSound from '../../../utils/reactionSound';
import { viewportIsMobile } from '../../../utils/viewport';
import { ReactionRow, ThreadReactions } from '../ReactionRow';

let host: HTMLDivElement;
const chip = () => host.querySelector<HTMLButtonElement>('.reaction-chip');

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  document.body.replaceChildren();
  preferences.value = { status: 'not-loaded' };
  vi.restoreAllMocks();
});

describe('ReactionRow experimental toggle gate', () => {
  it('renders nothing and skips fetching when reactions_enabled is off or unset', () => {
    const fetchSpy = vi.spyOn(reactionsApi, 'getReactions').mockResolvedValue([]);
    preferences.value = { status: 'loaded', data: {} };
    render(
      <ThreadReactions threadId="thread-1">
        <ReactionRow turnId="turn-1" side="reply" replyEventId="text-1" />
      </ThreadReactions>,
      host,
    );
    expect(host.querySelector('.reaction-row')).toBeNull();
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it('renders the reaction row when reactions_enabled is true', () => {
    vi.spyOn(reactionsApi, 'getReactions').mockResolvedValue([]);
    preferences.value = { status: 'loaded', data: { reactions_enabled: 'true' } };
    render(
      <ThreadReactions threadId="thread-1">
        <ReactionRow turnId="turn-1" side="reply" replyEventId="text-1" />
      </ThreadReactions>,
      host,
    );
    expect(host.querySelector('.reaction-row')).not.toBeNull();
    expect(host.querySelector('[aria-label="Add reaction"]')?.classList).toContain('inline-icon');
  });
});

describe('ReactionRow on a reply with no visible reply text', () => {
  const existing = {
    reaction_event_ids: ['reaction-1'], target: { turn_event_id: 'turn-1', side: 'reply' as const },
    emoji: '👍', label: 'You', mine: true, created: '',
  };

  async function renderReply(reactions: typeof existing[]) {
    vi.spyOn(reactionsApi, 'getReactions').mockResolvedValue(reactions);
    preferences.value = { status: 'loaded', data: { reactions_enabled: 'true' } };
    render(
      <ThreadReactions threadId="thread-1">
        <ReactionRow turnId="turn-1" side="reply" replyEventId={undefined} />
      </ThreadReactions>,
      host,
    );
    await vi.waitFor(() => expect(reactionsApi.getReactions).toHaveBeenCalled());
    await new Promise(resolve => setTimeout(resolve, 0));
  }

  it('keeps an existing chip but offers no add button', async () => {
    await renderReply([existing]);
    await vi.waitFor(() => expect(chip()?.textContent).toBe('👍1'));
    expect(host.querySelector('[aria-label="Add reaction"]')).toBeNull();
  });

  it('renders nothing when no reaction exists', async () => {
    await renderReply([]);
    expect(host.querySelector('.reaction-row')).toBeNull();
  });
});

describe('a reaction pill', () => {
  const target = { turn_event_id: 'turn-1', side: 'reply' as const };
  const mine = { reaction_event_ids: ['r1'], target, emoji: '👍', label: 'Me', mine: true, created: '' };
  const agent = { ...mine, reaction_event_ids: ['r2'], label: 'Agent', mine: false };
  let stored: reactionsApi.Reaction[];
  let post: ReturnType<typeof vi.spyOn>;
  let sound: ReturnType<typeof vi.spyOn>;

  async function draw(rows: reactionsApi.Reaction[], replyEventId: string | null = 'text-1') {
    stored = rows;
    vi.spyOn(reactionsApi, 'getReactions').mockImplementation(async () => stored);
    post = vi.spyOn(reactionsApi, 'postReaction').mockResolvedValue();
    sound = vi.spyOn(reactionSound, 'playReactionSound').mockResolvedValue();
    preferences.value = { status: 'loaded', data: { reactions_enabled: 'true' } };
    focusedThreadId.value = 'thread-1';
    render(
      <ThreadReactions threadId="thread-1"><ReactionRow turnId="turn-1" side="reply" replyEventId={replyEventId ?? undefined} /></ThreadReactions>,
      host,
    );
    await vi.waitFor(() => expect(host.querySelectorAll('.reaction-chip')).toHaveLength(new Set(rows.map(r => r.emoji)).size));
    await act(async () => {});
  }

  async function agentReacts() {
    stored = [...stored, agent];
    await act(async () => {
      handleThreadEvent({
        thread_id: 'thread-1', seq: null, event_id: 'r2',
        event: { type: 'ReactionAdded', target, emoji: '👍', reactor: {}, wakes: false, request_id: 'q' },
      });
      await new Promise(resolve => setTimeout(resolve, 0));
    });
  }

  const tap = () => act(async () => {
    chip()!.click();
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  const dialog = () => document.querySelector('[role=dialog][aria-label=Reactions]');

  afterEach(() => {
    focusedThreadId.value = null;
    viewportIsMobile.value = false;
    mobileView.value = 'thread';
    motionPreference.value = 'system';
  });

  it('names who reacted and shows whose it is', async () => {
    await draw([mine, agent]);
    expect(chip()?.getAttribute('aria-label')).toBe('👍 from You and Agent');
    expect(chip()?.dataset.tooltip).toBe('You and Agent');
    expect(chip()?.getAttribute('aria-pressed')).toBe('true');
    expect(chip()?.textContent).toBe('👍2');
  });

  it('adds the viewer on a tap, then takes only them away on the next', async () => {
    await draw([agent]);
    stored = [mine, agent];
    await tap();
    expect(post).toHaveBeenCalledWith('thread-1', expect.objectContaining({ emoji: '👍', target }));
    expect(chip()?.textContent).toBe('👍2');
    stored = [agent];
    await tap();
    expect(post).toHaveBeenLastCalledWith('thread-1', { reaction_event_ids: ['r1'] });
    expect(chip()?.textContent).toBe('👍1');
    expect(sound.mock.calls).toEqual([['own'], ['removed']]);
    expect(dialog()).toBeNull();
  });

  it('opens the details from a tap when the reply can take no reaction', async () => {
    await draw([agent], null);
    await tap();
    expect(post).not.toHaveBeenCalled();
    expect(dialog()).not.toBeNull();
  });

  it.each([
    ['a right-click', () => chip()!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))],
    ['Shift+F10', () => chip()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'F10', shiftKey: true, bubbles: true, cancelable: true }))],
  ])('opens the details from %s without toggling', async (_way, open) => {
    await draw([mine]);
    await act(async () => { open(); });
    expect(dialog()?.textContent).toContain('You');
    expect(post).not.toHaveBeenCalled();
  });

  it('opens the details from a long press, whose release does not toggle', async () => {
    await draw([mine]);
    vi.useFakeTimers();
    try {
      await act(async () => {
        chip()!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
        vi.advanceTimersByTime(1000);
      });
      await act(async () => {
        chip()!.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
        chip()!.click();
      });
    } finally { vi.useRealTimers(); }
    expect(dialog()).not.toBeNull();
    expect(post).not.toHaveBeenCalled();
  });

  it('pulses and sounds once when an agent reacts on screen', async () => {
    await draw([mine]);
    await agentReacts();
    expect(chip()?.textContent).toBe('👍2');
    expect(host.querySelector('.reaction-ring')).not.toBeNull();
    expect(sound.mock.calls).toEqual([['arrival']]);
  });

  it('keeps an arrival behind another pane silent and still, then and on return', async () => {
    await draw([mine]);
    viewportIsMobile.value = true;
    mobileView.value = 'content';
    await agentReacts();
    mobileView.value = 'thread';
    await act(async () => {});
    expect(chip()?.textContent).toBe('👍2');
    expect(host.querySelector('.reaction-ring')).toBeNull();
    expect(sound).not.toHaveBeenCalled();
  });

  it('draws no pulse under reduced motion, and a leaving pill still leaves', async () => {
    motionPreference.value = 'reduce';
    await draw([mine]);
    await agentReacts();
    expect(host.querySelector('.reaction-ring, .is-pulsing')).toBeNull();
    stored = [];
    await tap();
    await vi.waitFor(() => expect(chip()).toBeNull());
  });

  it('fades out the last pill, which takes no more taps', async () => {
    await draw([mine]);
    stored = [];
    await tap();
    expect(chip()?.classList).toContain('is-leaving');
    expect(chip()?.hasAttribute('inert')).toBe(true);
    await vi.waitFor(() => expect(chip()).toBeNull());
  });
});
