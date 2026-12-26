import { describe, expect, it } from 'vitest';
import { awaitsAgentRead } from '../thread-events';
import { statusLabel } from '../exchange-status';
import type { ResponseEvent } from '../types';
import { stepRowText } from '../../components/chat/chat-exchange-parts';

const placeholder: ResponseEvent = { type: 'step', description: 'Thinking', outcome: 'pending' };

describe('a coding-agent message the agent has not read yet', () => {
  it('waits, rather than requesting or thinking, while only Sent', () => {
    for (const events of [[], [placeholder]]) {
      const waiting = awaitsAgentRead(true, 'sent', 'pending', events);
      expect(waiting).toBe(true);
      expect(statusLabel('pending', events.length > 0, waiting).label).toBe('Waiting');
    }
    expect(statusLabel('coding-agent-working', true, true).label).toBe('Waiting');
    expect(stepRowText(placeholder as Extract<ResponseEvent, { type: 'step' }>, true).description)
      .toBe('Waiting for the agent to read this');
  });

  it('is the agent\'s own turn once it is read', () => {
    expect(awaitsAgentRead(true, 'read', 'pending', [placeholder])).toBe(false);
  });

  it('is the agent\'s own turn once the agent shows output', () => {
    const thought: ResponseEvent = { ...placeholder, thinkingText: 'Looking at the timeline' };
    const tool: ResponseEvent = { type: 'step', description: 'Run ls', outcome: 'pending' };
    const text: ResponseEvent = { type: 'text', md: 'On it.' };
    for (const event of [thought, tool, text]) {
      expect(awaitsAgentRead(true, 'sent', 'pending', [event])).toBe(false);
    }
  });

  it('leaves a chat turn Requesting: its Sent is the request itself', () => {
    expect(awaitsAgentRead(false, 'sent', 'pending', [])).toBe(false);
    expect(statusLabel('pending', false).label).toBe('Requesting');
  });

  it('does not relabel a settled turn', () => {
    expect(awaitsAgentRead(true, 'sent', 'done', [])).toBe(false);
    expect(statusLabel('done', false, true).label).toBe('Done');
  });
});
