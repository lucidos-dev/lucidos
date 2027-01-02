// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

import { describeInitiator } from '../ChatExchange';
import { UNSAVED_GRANT_NOTE } from '../../../generated/permission-notes';
import type { Exchange, StoredEvent } from '../../../store/thread-events';

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
});

const ids = { request_id: 'req-1', tool_use_id: 'tu-1' };
const offer = { narrow: 'Bash(ls:*)', session: 'Bash(ls:*)' };

const lanes: [string, StoredEvent, string][] = [
  [
    'coding agent',
    { type: 'CodingAgentPermissionRequest', ...ids, tool_name: 'Bash', input: { command: 'ls' }, summary: 'Bash ls', grant_offer: offer } as StoredEvent,
    'CodingAgentPermissionResolved',
  ],
  [
    'command',
    { type: 'CommandPermissionRequested', ...ids, tool_name: 'run_bash', command: 'ls', summary: '', grant_offer: offer } as StoredEvent,
    'CommandPermissionResolved',
  ],
  [
    'MCP',
    { type: 'McpPermissionRequested', ...ids, server_id: 's', server_name: 'Slack', tool_name: 'post', arguments_summary: '{}' } as StoredEvent,
    'McpPermissionResolved',
  ],
];

function showAnswered(request: StoredEvent, resolvedType: string, verdict: Record<string, unknown>) {
  const resolved = { type: resolvedType, request_id: 'req-1', allowed: true, ...verdict } as StoredEvent;
  const exchange: Exchange = { userEvent: request, userSeq: 0, steps: [{ event: resolved, seq: 1 }] };
  const { details } = describeInitiator(exchange, '', [], 't', false, true);
  act(() => { render(<>{details}</>, host); });
}

describe.each(lanes)('a %s card whose longer permission was not saved', (_lane, request, resolvedType) => {
  it('shows Allow once as the pick and says Lucidos will ask again', () => {
    showAnswered(request, resolvedType, { unsaved_scope: 'narrow' });
    expect(host.querySelector('.permission-btn-picked')?.textContent).toContain('Allow once');
    expect(host.querySelector('.permission-resolution-note')?.textContent).toBe(UNSAVED_GRANT_NOTE);
  });

  it('says nothing of the kind on an event without the field', () => {
    showAnswered(request, resolvedType, {});
    expect(host.querySelector('.permission-btn-picked')?.textContent).toContain('Allow once');
    expect(host.textContent).not.toContain(UNSAVED_GRANT_NOTE);
  });
});
