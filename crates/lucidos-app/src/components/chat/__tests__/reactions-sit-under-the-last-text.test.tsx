// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import * as reactionsApi from '../../../api/client/reactions';
import { detailsExpanded, preferences, stepsExpanded } from '../../../store/store';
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

function draw(steps: Exchange['steps']) {
  const exchange: Exchange = {
    userEvent: { type: 'MessageReceived', text: 'go', created: '2026-01-01T12:00:00Z', _eventId: 'm1' } as StoredEvent,
    userSeq: 1,
    steps,
  };
  act(() => render(
    <ThreadReactions threadId="t1">
      <ChatExchange
        exchange={exchange}
        revision={steps.length}
        streamingBuffer=""
        isLast={true}
        threadId="t1"
        threadIsCC={false}
        threadIdle={false}
        threadAwaitingAnswer={false}
        threadCanceling={false}
      />
    </ThreadReactions>,
    host,
  ));
}

const rows = () => host.querySelectorAll('.reaction-row[data-side=reply]');
const above = () => rows()[0].previousElementSibling?.textContent?.trim();

it('draws the row between the last text and the steps after it', () => {
  draw([text(2, 'First.'), ...tool(3), text(5, 'Second.'), ...tool(6)]);
  expect(rows()).toHaveLength(1);
  expect(above()).toBe('Second.');
  expect(rows()[0].nextElementSibling?.querySelectorAll('.inline-step')).toHaveLength(1);
});

it('moves the same row down when new text lands, so an open picker survives', () => {
  const start = [text(2, 'First.'), ...tool(3)];
  draw(start);
  const before = rows()[0];
  expect(above()).toBe('First.');
  draw([...start, text(5, 'Second.')]);
  expect(rows()).toHaveLength(1);
  expect(rows()[0]).toBe(before);
  expect(above()).toBe('Second.');
});

it('draws no row for a reply of steps alone', () => {
  draw(tool(2));
  expect(host.querySelector('.inline-step')).not.toBeNull();
  expect(rows()).toHaveLength(0);
});

it.each(['true', 'false'])('copies the message and the reply with reactions_enabled %s', (enabled) => {
  preferences.value = { status: 'loaded', data: { reactions_enabled: enabled } };
  const copy = vi.spyOn(clipboard, 'copyToClipboard').mockResolvedValue();
  draw([text(2, 'First.'), ...tool(3), text(5, '**Second.**')]);
  host.querySelector<HTMLButtonElement>('[aria-label="Copy message"]')!.click();
  host.querySelector<HTMLButtonElement>('[aria-label="Copy response"]')!.click();
  expect(copy.mock.calls).toEqual([['go', 'Message copied'], ['First.\n\n**Second.**', 'Response copied']]);
});
