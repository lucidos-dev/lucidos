// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { renderExchanges } from '../CreateThreadView';
import { makeThreadState } from '../../../store/actions/threads-test-helpers';
import { threadMap } from '../../../store/store';
import { computeExchanges, handleEvent, isUningestedMessage, type ThreadEvent, type ThreadState } from '../../../store/thread-events';

const THREAD = 't1';
const REQUEST = 'request';
const CLAIM = { type: 'ChatTurnSettingsResolved', model: 'chat-model', request_event_id: REQUEST } as const;
const SPOKEN = { type: 'SpokenMessageReceived', session_id: 'call', text: 'One more detail.' } as const;
const TOOL = { type: 'ToolCalled', name: 'list_files', args: {}, request_event_id: REQUEST } as const;

let host: HTMLDivElement;
let thread: ThreadState;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  thread = makeThreadState(THREAD, { meta: { status: 'running' }, eventsLoaded: true });
  threadMap.value = new Map([[THREAD, thread]]);
});

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
  threadMap.value = new Map();
});

function append(event: ThreadEvent, eventId?: string) {
  const seq = thread.events.size + 1;
  const created = `2026-01-01T00:00:0${seq}Z`;
  expect(handleEvent(threadMap.value, THREAD, seq, event, created, eventId).applied).toBe(true);
}

function draw() {
  const exchanges = computeExchanges(thread);
  act(() => { render(<div>{renderExchanges(exchanges, THREAD, '')}</div>, host); });
  return exchanges;
}

function badge(seq: number) {
  return host.querySelector(`.chat-exchange[data-user-seq="${seq}"] .response-panel .exchange-status-label`)?.textContent;
}

function typedRequest() {
  append({ type: 'MessageReceived', text: 'Check the workspace.', mode: 'human' }, REQUEST);
}

it('redraws the mounted row on the metadata-only claim and still reads Done on a reply', () => {
  typedRequest();
  const [request] = draw();
  expect(badge(1)).toBe('Requesting');
  const row = host.querySelector('.chat-exchange');
  const revision = request.revision ?? 0;

  append(CLAIM);
  const [claimed] = draw();
  expect(claimed).toBe(request);
  expect(claimed.steps).toEqual([]);
  expect(isUningestedMessage(claimed)).toBe(true);
  expect(claimed.revision).toBe(revision + 1);
  expect(host.querySelector('.chat-exchange')).toBe(row);
  expect(badge(1)).toBe('Working');

  append({ type: 'TextStreamed', text: 'All clear.', request_event_id: REQUEST });
  append({ type: 'ResponseGenerated', text: 'All clear.', request_event_id: REQUEST });
  draw();
  expect(badge(1)).toBe('Done');
});

it.each([CLAIM, TOOL])('stays Working across a spoken handover after $type', (started) => {
  typedRequest();
  append(started);
  draw();
  expect(badge(1)).toBe('Working');

  append(SPOKEN);
  const [, spoken] = draw();
  expect(spoken.steps).toEqual([]);
  expect(badge(3)).toBe('Working');
});

it('draws Working on the caller’s row when the doer claims the delegation', () => {
  append({ type: 'VoiceSessionStarted', session_id: 'call' });
  append(SPOKEN);
  append({ type: 'WorkDelegated', session_id: 'call', reason: 'Check the workspace.' }, REQUEST);
  draw();
  expect(badge(2)).toBe('Requesting');

  append(CLAIM);
  draw();
  expect(badge(2)).toBe('Working');
});

it('keeps an unwoken handover Requesting until a claim for the original request reaches it', () => {
  typedRequest();
  draw();
  append(SPOKEN);
  const [, spoken] = draw();
  expect(badge(2)).toBe('Requesting');

  append({ ...CLAIM, request_event_id: 'other-request' });
  draw();
  expect(badge(2)).toBe('Requesting');

  append(CLAIM);
  const [, claimed] = draw();
  expect(claimed).toBe(spoken);
  expect(claimed.steps).toEqual([]);
  expect(badge(2)).toBe('Working');
});

it('retires a permission-held chat message from the queue once claimed', () => {
  append(
    {
      type: 'CommandPermissionRequested',
      request_id: 'perm-1',
      tool_use_id: 'tu-1',
      tool_name: 'bash',
      command: 'echo hi',
      summary: 'Run echo hi',
    },
    'perm-1',
  );
  append({ type: 'MessageReceived', text: 'after permission', queued_for_permission: true } as ThreadEvent, REQUEST);
  draw();
  expect(host.querySelector('.exchange-status-queued')).not.toBeNull();
  expect(host.querySelector('.queued-message-edit')).not.toBeNull();

  append(CLAIM);
  draw();
  expect(host.querySelector('.exchange-status-queued')).toBeNull();
  expect(host.querySelector('.queued-message-edit')).toBeNull();
  expect(badge(2)).toBe('Working');
});
