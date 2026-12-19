// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ChatExchange } from '../ChatExchange';
import type { StoredEvent } from '../../../store/thread-events';
import { makeExchange } from '../../../store/__tests__/fixtures';
import { unsentMessages } from '../../../store/unsentMessages';
import { diagnosticDialog } from '../../../store/diagnostics';

const TS = '2026-01-01T12:00:00Z';
let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  unsentMessages.value = new Map();
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
  unsentMessages.value = new Map();
  diagnosticDialog.value = null;
});

function mountFailed(userSeq: number, unsent = userSeq < 0): HTMLElement | null {
  const exchange = {
    ...makeExchange(
      { type: 'MessageReceived', text: 'hello', mode: 'human', created: TS, _eventId: 'e-1', _unsent: unsent || undefined } as StoredEvent,
      [{ seq: userSeq + 1, event: { type: 'ResponseFailed', error: 'no answer', created: TS, _eventId: 'e-2', _unsent: unsent || undefined } as StoredEvent }],
    ),
    userSeq,
  };
  act(() => {
    render(
      <ChatExchange
        exchange={exchange}
        revision={0}
        streamingBuffer=""
        isLast={true}
        threadId="tid"
        threadIsCC={false}
        sessionCodingAgent="claude-code"
        threadIdle={true}
        threadAwaitingAnswer={false}
        threadCanceling={false}
      />,
      host,
    );
  });
  return host.querySelector('.exchange-error');
}

describe('the failure card', () => {
  it('reads Not sent and offers Retry for an unsent message', () => {
    unsentMessages.value = new Map([['e-1', {
      threadId: 'tid',
      body: { message: 'hello', mode: 'human', event_id: 'e-1', thread_id: 'tid' } as never,
      failedRetries: 0,
      settlement: { kind: 'follow-up' },
    }]]);
    const card = mountFailed(-2);
    expect(card?.querySelector('strong')?.textContent).toBe('Not sent');
    expect(card?.querySelector('button.exchange-error-retry')?.textContent?.trim()).toBe('Retry');
    expect(card?.querySelector('button.exchange-error-discard')?.textContent?.trim()).toBe('Discard');
  });

  it('quotes the message it would retry, since live output can push the card far below its bubble', () => {
    unsentMessages.value = new Map([['e-1', {
      threadId: 'tid',
      body: { message: 'Connection not good?', mode: 'human', event_id: 'e-1', thread_id: 'tid' } as never,
      failedRetries: 0,
      settlement: { kind: 'follow-up' },
    }]]);
    const card = mountFailed(-2);
    expect(card?.querySelector('.exchange-error-quote')?.textContent).toBe('Connection not good?');
  });

  it('puts Retry, the primary action, last in the row', () => {
    unsentMessages.value = new Map([['e-1', {
      threadId: 'tid',
      body: { message: 'hello', mode: 'human', event_id: 'e-1', thread_id: 'tid' } as never,
      failedRetries: 0,
      settlement: { kind: 'follow-up' },
    }]]);
    const buttons = [...(mountFailed(-2)?.querySelectorAll('.exchange-error-actions button') ?? [])];
    expect(buttons.map((b) => b.textContent?.trim())).toEqual(['Discard', 'Retry']);
  });

  it('reports the failed reply for a turn the engine recorded, without offering an unsent retry', () => {
    unsentMessages.value = new Map([['e-1', {
      threadId: 'tid',
      body: { message: 'hello', mode: 'human', event_id: 'e-1', thread_id: 'tid' } as never,
      failedRetries: 0,
      settlement: { kind: 'follow-up' },
    }]]);
    const card = mountFailed(10);
    expect(card?.querySelector('strong')?.textContent).toBe('The reply failed');
    const buttons = [...(card?.querySelectorAll<HTMLButtonElement>('.exchange-error-actions button') ?? [])];
    expect(buttons.map(button => button.textContent)).toEqual(['Report problem']);
    act(() => buttons[0].click());
    expect(diagnosticDialog.value?.context).toEqual({ thread_id: 'tid', failed_event_id: 'e-2' });
  });
});
