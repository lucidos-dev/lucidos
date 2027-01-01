// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';

import * as reactionsApi from '../../../api/client/reactions';
import { preferences } from '../../../store/store';
import { ChatExchange } from '../ChatExchange';
import { ThreadReactions } from '../ReactionRow';
import type { CodingAgent } from '../../../api/types';
import type { Exchange, StoredEvent } from '../../../store/thread-events';

const queued: Exchange = {
  userEvent: {
    type: 'MessageReceived',
    text: 'also check the totals',
    created: '2026-09-24T06:13:00Z',
    _eventId: 'm2',
  } as StoredEvent,
  userSeq: 2,
  steps: [],
  awaitingRead: true,
};

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  preferences.value = { status: 'not-loaded' };
  vi.restoreAllMocks();
});

function draw(threadIsCC: boolean, sessionCodingAgent: CodingAgent = 'claude-code', isQueued = true): void {
  render(
    <ThreadReactions threadId="t1"><ChatExchange
      exchange={queued}
      revision={0}
      streamingBuffer=""
      isLast={false}
      isQueued={isQueued}
      readMarker="sent"
      threadId="t1"
      threadIsCC={threadIsCC}
      sessionCodingAgent={sessionCodingAgent}
      threadIdle={false}
      threadAwaitingAnswer={false}
      threadCanceling={false}
    /></ThreadReactions>,
    host,
  );
}

const edit = () => host.querySelector('.queued-message-edit');
const bin = () => host.querySelector('.queued-message-remove');

describe('a queued message', () => {
  it('draws Edit, the bin, copy and the emoji button on one row inside the bubble, the emoji button last', () => {
    vi.spyOn(reactionsApi, 'getReactions').mockResolvedValue([]);
    preferences.value = { status: 'loaded', data: { reactions_enabled: 'true' } };
    draw(true);
    const row = host.querySelector('.user-bubble > .reaction-row');
    expect([...row!.querySelectorAll('button')].map(b => b.getAttribute('aria-label')))
      .toEqual(['Edit queued message', 'Remove queued message', 'Copy message', 'Add reaction']);
  });

  it('offers Edit and a bin inside the bubble on a Claude Code thread, leaving Queued clean in the header', () => {
    draw(true);
    expect(host.textContent).toContain('Queued');
    expect(host.textContent).not.toContain('Sent');
    expect(edit()).not.toBeNull();
    expect(bin()).not.toBeNull();
    const header = host.querySelector('.initiator-header');
    const actions = host.querySelector('.user-bubble .queued-message-actions');
    expect(header?.querySelector('.queued-message-edit')).toBeNull();
    expect(header?.querySelector('.queued-message-remove')).toBeNull();
    expect(actions?.contains(edit())).toBe(true);
    expect(actions?.contains(bin())).toBe(true);
  });

  it('offers Edit and a bin on a Pi thread, whose driver withdraws from its queue', () => {
    draw(true, 'pi');
    expect(host.textContent).toContain('Queued');
    expect(edit()).not.toBeNull();
    expect(bin()).not.toBeNull();
  });

  it('offers Edit and a bin on a Lucidos Agent thread', () => {
    draw(false);
    expect(edit()).not.toBeNull();
    expect(bin()).not.toBeNull();
  });

  it('offers neither on a Codex thread, whose follow-up redirects the turn', () => {
    draw(true, 'codex');
    expect(host.textContent).toContain('Queued');
    expect(edit()).toBeNull();
    expect(bin()).toBeNull();
  });

  it('offers neither once it is no longer queued', () => {
    draw(true, 'claude-code', false);
    expect(edit()).toBeNull();
    expect(bin()).toBeNull();
  });
});
