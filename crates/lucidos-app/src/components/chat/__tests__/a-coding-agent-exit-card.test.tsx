// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ChatExchange } from '../ChatExchange';
import type { CodingAgent } from '../../../api/types';
import type { CodingAgentExit, StoredEvent } from '../../../store/thread-events';
import { makeExchange } from '../../../store/__tests__/fixtures';
import { unsentMessages } from '../../../store/unsentMessages';

const continueThread = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock('../../../api/client', async (importOriginal) => ({ ...(await importOriginal<object>()), continueThread }));

const TS = '2026-01-01T12:00:00Z';
const GATEWAY_WORDS = 'Could not reach claude-gateway.example.com. Check your network connection.';
let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  unsentMessages.value = new Map();
  continueThread.mockClear();
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
});

function mount(opts: { agentExit?: CodingAgentExit; agent?: CodingAgent; isLast?: boolean; response?: StoredEvent[] }): HTMLElement | null {
  const response: StoredEvent[] = opts.response ?? [
    { type: 'ResponseFailed', error: GATEWAY_WORDS, agent_exit: opts.agentExit, created: TS, _eventId: 'e-2' },
  ];
  const exchange = makeExchange(
    { type: 'MessageReceived', text: 'hello', mode: 'human', created: TS, _eventId: 'e-1' } as StoredEvent,
    response.map((event, index) => ({ event, seq: index + 2 })),
  );
  act(() => {
    render(
      <ChatExchange
        exchange={exchange}
        revision={0}
        streamingBuffer=""
        isLast={opts.isLast ?? true}
        threadId="tid"
        threadIsCC={true}
        sessionCodingAgent={opts.agent ?? 'claude-code'}
        threadIdle={false}
        threadAwaitingAnswer={false}
        threadCanceling={false}
      />,
      host,
    );
  });
  return host.querySelector('.exchange-error');
}

const actions = (card: HTMLElement | null) => [...(card?.querySelectorAll<HTMLButtonElement>('.exchange-error-actions button') ?? [])];
const labels = (card: HTMLElement | null) => actions(card).map(button => button.textContent?.trim());

describe('the coding-agent exit card', () => {
  it('shows the heading, the CLI words verbatim, the reason and Try again for a start failure', () => {
    const card = mount({ agentExit: { stage: 'startup', code: 1 } });
    expect(card?.querySelector('strong')?.textContent).toBe('Claude Code could not start');
    expect(card?.querySelector('.exchange-error-output')?.textContent).toBe(GATEWAY_WORDS);
    expect(card?.querySelector('.exchange-error-reason')?.textContent).toBe(
      'It exited with code 1 before its session began. A start failure usually repeats until its cause is fixed.',
    );
    expect(labels(card)).toEqual(['Report problem', 'Try again']);
  });

  it('names Codex for a Codex thread', () => {
    const card = mount({ agentExit: { stage: 'startup', code: 1 }, agent: 'codex' });
    expect(card?.querySelector('strong')?.textContent).toBe('Codex could not start');
  });

  it('calls a mid-turn exit a stop', () => {
    const card = mount({ agentExit: { stage: 'mid_turn', code: 1 } });
    expect(card?.querySelector('strong')?.textContent).toBe('Claude Code stopped unexpectedly');
  });

  it('Try again calls the existing continue endpoint for this thread', async () => {
    const card = mount({ agentExit: { stage: 'startup', code: 1 } });
    await act(async () => { actions(card).find(button => button.textContent === 'Try again')?.click(); });
    expect(continueThread).toHaveBeenCalledWith('tid');
  });

  it('offers Try again only on the latest turn, since a later turn means it was already tried', () => {
    expect(labels(mount({ agentExit: { stage: 'startup', code: 1 }, isLast: false }))).toEqual(['Report problem']);
  });

  it.each([
    'This landing batch landed. Start a new coding-agent thread for follow-up work.',
    'This landing batch failed: 402 Payment Required. Apply its changes again in this workspace to start a new landing batch.',
  ])('never invites another turn on a closed lane: %s', error => {
    const card = mount({ response: [{ type: 'ResponseFailed', error, created: TS, _eventId: 'e-2' }] });
    expect(card?.textContent).toContain(error);
    expect(card?.textContent).not.toContain('try again');
    expect(labels(card)).not.toContain('Try again');
  });

  it('keeps the old card for a failure with no agent_exit', () => {
    const card = mount({});
    expect(card?.querySelector('strong')?.textContent).toBe('The reply failed');
    expect(card?.querySelector('.exchange-error-output')).toBeNull();
    expect(card?.textContent).toContain('Send a message to try again.');
    expect(labels(card)).toEqual(['Report problem']);
  });
});

it('shows an unavailable Codex review with its host fix and no retry prompt', () => {
  const text = 'Codex review unavailable on this host. Landlock truncation protection is missing. Use Linux 6.2 or later with Landlock enabled.';
  const card = mount({
    agent: 'codex',
    response: [
      { type: 'CodingAgentTextStreamed', text, coding_agent: 'codex', created: TS, _eventId: 'e-2' },
      { type: 'ResponseGenerated', text, created: TS, _eventId: 'e-3' },
    ],
  });
  expect(card).toBeNull();
  expect(host.textContent).toContain(text);
  expect(host.textContent).not.toContain('Send a message to try again.');
});
