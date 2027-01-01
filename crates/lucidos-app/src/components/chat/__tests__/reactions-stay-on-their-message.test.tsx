// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import * as reactionsApi from '../../../api/client/reactions';
import { detailsExpanded, preferences, stepsExpanded } from '../../../store/store';
import type { SideQuestion } from '../../../store/sideQuestions';
import type { Exchange, StoredEvent } from '../../../store/thread-events';
import * as clipboard from '../../../utils/clipboard';
import { ChatExchange } from '../ChatExchange';
import { ThreadReactions } from '../ReactionRow';

const at = (seq: number, event: Record<string, unknown>) => ({
  seq,
  event: { created: '2026-01-01T12:00:00Z', _eventId: `e${seq}`, ...event } as StoredEvent,
});
const text = (seq: number, words: string) => at(seq, { type: 'TextStreamed', text: words });
const tool = (seq: number) => [
  at(seq, { type: 'ToolCalled', name: 'search', args: {} }),
  at(seq + 1, { type: 'ToolResult', name: 'search', result: 'ok' }),
];

let host: HTMLDivElement;

beforeEach(() => {
  vi.spyOn(reactionsApi, 'getReactions').mockResolvedValue([]);
  preferences.value = { status: 'loaded', data: { reactions_enabled: 'true' } };
  stepsExpanded.value = true;
  detailsExpanded.value = true;
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  preferences.value = { status: 'not-loaded' };
  vi.restoreAllMocks();
});

function draw(steps: Exchange['steps'], sideQuestions: SideQuestion[] = []) {
  drawExchange({
    userEvent: { type: 'MessageReceived', text: 'go', created: '2026-01-01T12:00:00Z', _eventId: 'm1' } as StoredEvent,
    userSeq: 1,
    steps,
  }, sideQuestions);
}

function drawPageStartingMidTurn(steps: Exchange['steps']) {
  drawExchange({ userEvent: steps[0].event, userSeq: steps[0].seq, steps, continuationFragment: true });
}

function drawExchange(exchange: Exchange, sideQuestions: SideQuestion[] = []) {
  act(() => render(
    <ThreadReactions threadId="t1">
      <ChatExchange
        exchange={exchange}
        revision={exchange.steps.length}
        streamingBuffer=""
        isLast={true}
        threadId="t1"
        threadIsCC={false}
        threadIdle={false}
        threadAwaitingAnswer={false}
        threadCanceling={false}
        sideQuestions={sideQuestions}
      />
    </ThreadReactions>,
    host,
  ));
}

const messages = () => [...host.querySelectorAll<HTMLElement>('.response-message')];
const words = () => messages().map(m => m.querySelector('.response-chunk')!.textContent!.trim());
const chips = () => messages().map(m => [...m.querySelectorAll<HTMLElement>('.reaction-chip')].map(c => c.dataset.emoji));
const button = (at: number, label: string) => messages()[at].querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;
const picker = () => document.querySelector('[role=dialog][aria-label="Add reaction"]');
const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });

const stored = (reply_event_id: string | undefined, emoji = '👍') => ({
  reaction_event_ids: [`${reply_event_id}-${emoji}`], target: { turn_event_id: 'm1', side: 'reply' as const },
  reply_event_id, emoji, reactor: 0, label: 'You', mine: true, created: '',
});

it('draws one row on every message, during the turn and after it', () => {
  const steps = [text(2, 'First.'), ...tool(3), text(5, 'Second.'), ...tool(6)];
  draw(steps);
  expect(words()).toEqual(['First.', 'Second.']);
  expect(host.querySelectorAll('.reaction-row[data-side=reply]')).toHaveLength(2);
  draw([...steps, at(8, { type: 'ResponseGenerated', text: 'Second.' })]);
  expect(host.querySelectorAll('.response-message .reaction-row')).toHaveLength(2);
});

it('leaves a pill on its message when a second one lands', async () => {
  vi.mocked(reactionsApi.getReactions).mockResolvedValue([stored('e2')]);
  const start = [text(2, 'First.'), ...tool(3)];
  draw(start);
  await vi.waitFor(() => expect(chips()).toEqual([['👍']]));
  draw([...start, text(5, 'Second.')]);
  await settle();
  expect(chips()).toEqual([['👍'], []]);
});

it('draws a reaction that names no text under the last message', async () => {
  vi.mocked(reactionsApi.getReactions).mockResolvedValue([stored(undefined)]);
  draw([text(2, 'First.'), ...tool(3), text(5, 'Second.')]);
  await vi.waitFor(() => expect(chips()).toEqual([[], ['👍']]));
});

it('keeps an open picker while the Thinking step moves away and more text lands', async () => {
  const thinking = at(3, { type: 'ThoughtStreamed', text: '' });
  const start = [text(2, 'First.'), thinking, text(4, 'Second.')];
  draw(start);
  await settle();
  act(() => button(1, 'Add reaction').click());
  await vi.waitFor(() => expect(picker()).not.toBeNull());
  const row = messages()[1];
  const open = picker();
  const called = [...start, ...tool(5)];
  draw(called);
  await settle();
  draw([...called, text(7, 'Third.')]);
  await settle();
  expect(words()).toEqual(['First.', 'Second.', 'Third.']);
  expect(messages()[1]).toBe(row);
  expect(picker()).toBe(open);
});

it('keeps emojis, reactions and copy on a page that starts mid-turn', async () => {
  vi.mocked(reactionsApi.getReactions).mockResolvedValue([stored('e4')]);
  const post = vi.spyOn(reactionsApi, 'postReaction').mockResolvedValue();
  const copy = vi.spyOn(clipboard, 'copyToClipboard').mockResolvedValue();
  drawPageStartingMidTurn([...tool(2), text(4, 'First.'), ...tool(5), text(7, 'Second.')]);
  await vi.waitFor(() => expect(chips()).toEqual([['👍'], []]));
  button(1, 'Copy message').click();
  expect(copy).toHaveBeenCalledWith('Second.', 'Message copied');
  expect(button(1, 'Add reaction')).not.toBeNull();
  await act(async () => messages()[0].querySelector<HTMLButtonElement>('.reaction-chip')!.click());
  expect(post).toHaveBeenCalledWith('t1', { reaction_event_ids: ['e4-👍'] });
});

it('offers no new reaction on a text the page itself opens with', async () => {
  drawPageStartingMidTurn([text(4, 'First.'), ...tool(5)]);
  await settle();
  expect(button(0, 'Copy message')).not.toBeNull();
  expect(button(0, 'Add reaction')).toBeNull();
});

it('draws no row for a reply of steps alone', () => {
  draw(tool(2));
  expect(host.querySelector('.inline-step')).not.toBeNull();
  expect(host.querySelector('.reaction-row[data-side=reply]')).toBeNull();
});

it('hides the emojis of the earlier messages with them', async () => {
  vi.mocked(reactionsApi.getReactions).mockResolvedValue([stored('e2')]);
  detailsExpanded.value = false;
  draw([text(2, 'First.'), ...tool(3), text(5, 'Second.')]);
  await settle();
  expect(words()).toEqual(['Second.']);
  expect(host.querySelector('.response-panel .reaction-chip')).toBeNull();
});

it('draws one row, after the last part, on a message a side question splits', async () => {
  vi.mocked(reactionsApi.getReactions).mockResolvedValue([stored('e2')]);
  const copy = vi.spyOn(clipboard, 'copyToClipboard').mockResolvedValue();
  draw([text(2, 'One.\n\n'), text(5, 'Two.')], [{
    id: 'q', threadId: 't1', question: 'Why?', imageHashes: [], afterSeq: 3, dismissed: false, asks: 1, status: 'pending',
  }]);
  await vi.waitFor(() => expect(chips()).toEqual([['👍']]));
  expect(host.querySelectorAll('.response-chunk')).toHaveLength(2);
  expect(words()).toEqual(['Two.']);
  button(0, 'Copy message').click();
  expect(copy).toHaveBeenCalledWith('One.\n\nTwo.', 'Message copied');
});

it.each(['true', 'false'])('copies only its own message with reactions_enabled %s', (enabled) => {
  preferences.value = { status: 'loaded', data: { reactions_enabled: enabled } };
  const copy = vi.spyOn(clipboard, 'copyToClipboard').mockResolvedValue();
  draw([text(2, '\n    indented code\n'), ...tool(3), text(5, '**Second.**')]);
  host.querySelector<HTMLButtonElement>('.initiator-panel [aria-label="Copy message"]')!.click();
  button(0, 'Copy message').click();
  button(1, 'Copy message').click();
  expect(copy.mock.calls).toEqual([
    ['go', 'Message copied'], ['    indented code', 'Message copied'], ['**Second.**', 'Message copied'],
  ]);
});
