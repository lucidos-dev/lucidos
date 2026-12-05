import { describe, expect, it } from 'vitest';
import { sessionCodingAgents, type Exchange } from '../exchange';
import type { CodingAgent } from '../../../api/types';

function turn(session?: { agent?: CodingAgent }): Exchange {
  return {
    userEvent: { type: 'MessageReceived', text: 'Start a turn' },
    userSeq: 1,
    steps: session
      ? [{ seq: 2, event: { type: 'SessionStarted', session_id: 'session', coding_agent: session.agent } }]
      : [],
  };
}

describe('sessionCodingAgents', () => {
  it.each(['pi', 'codex'] as const)('uses the known %s thread backend before session identity arrives', (backend) => {
    expect(sessionCodingAgents([turn(), turn({})], backend)).toEqual([backend, backend]);
  });

  it('leaves the backend unknown when neither the summary nor the session records it', () => {
    expect(sessionCodingAgents([turn(), turn({})])).toEqual([undefined, undefined]);
  });

  it('keeps recorded session identity across missing fields and later backend changes', () => {
    expect(sessionCodingAgents([turn(), turn({ agent: 'pi' }), turn({}), turn({ agent: 'codex' })], 'codex'))
      .toEqual(['pi', 'pi', 'pi', 'codex']);
  });
});
