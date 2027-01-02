import type { CodingAgentExit } from '../../store/thread-events';
import type { CodingAgent } from '../../api/types';

import { CODING_AGENT_LABEL, CODING_AGENT_NAME } from '../../utils/formatChannel';
export { CODING_AGENT_NAME };

export function agentExitCopy(exit: CodingAgentExit, agent?: CodingAgent): { heading: string; reason: string } {
  const name = agent ? CODING_AGENT_NAME[agent] : CODING_AGENT_LABEL;
  const heading = exit.stage === 'startup' ? `${name} could not start` : `${name} stopped unexpectedly`;
  return { heading, reason: agentExitReason(exit) };
}

export function agentExitReason(exit: CodingAgentExit): string {
  const exited = exit.code === undefined ? 'It exited' : `It exited with code ${exit.code}`;
  if (exit.stage !== 'startup') return `${exited} in the middle of a reply.`;
  const cause = exit.code === undefined ? 'The session did not begin.' : `${exited} before its session began.`;
  return `${cause} A start failure usually repeats until its cause is fixed.`;
}
