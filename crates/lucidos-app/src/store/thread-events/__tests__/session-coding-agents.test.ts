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

  it('reads the turn backend directly from ContextCaptured producer even before a handoff with no prior SessionStarted', () => {
    const capturedTurn: Exchange = {
      userEvent: { type: 'MessageReceived', text: 'Pre-handoff turn' },
      userSeq: 1,
      steps: [{ seq: 2, event: { type: 'ContextCaptured', producer: 'pi', model: 'gemini-4-neon', context_window: 1000000, sections: [], estimated_total_tokens: 100 } }],
    };
    const handoffTurn: Exchange = {
      userEvent: { type: 'MessageReceived', text: 'Handoff turn' },
      userSeq: 3,
      steps: [{ seq: 4, event: { type: 'SessionStarted', session_id: 's2', coding_agent: 'codex', continuity: { kind: 'handoff', opening: 'narrative', message: 'Carry on.' } } }],
    };
    expect(sessionCodingAgents([capturedTurn, handoffTurn], 'codex')).toEqual(['pi', 'codex']);
  });

  it('uses priorBackend when no SessionStarted is in the loaded page', () => {
    expect(sessionCodingAgents([turn(), turn()], 'codex', undefined, 'pi')).toEqual(['pi', 'pi']);
  });
});
