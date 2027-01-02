import { AGENT_CATALOG, type AgentCapabilities } from '@lucidos/agent-catalog';
import type { ThreadComposeState, ThreadMeta } from '../../store/thread-events';
import { type ComposeMode, currentComposeMode } from '../../store/actions/compose';
import { getDraft } from '../../store/composeDrafts';
import type { CodingAgent } from '../../api/types';

export type SkillInvocation = AgentCapabilities['skill_invocation'];

export function skillInvocationFor(agent: CodingAgent | null | undefined): SkillInvocation {
  if (agent == null) return 'none';
  return AGENT_CATALOG.find((entry) => entry.id === agent)?.capabilities.skill_invocation ?? 'none';
}

export function hasCommandMenu(agent: CodingAgent | null | undefined): boolean {
  return skillInvocationFor(agent) !== 'none';
}

interface ComposeFocus {
  meta: {
    id: string;
    state: ThreadComposeState;
    channel: ThreadMeta['channel'];
    codingAgent?: CodingAgent;
  };
}

export function effectiveSendMode(focusedThread: ComposeFocus | undefined): ComposeMode {
  if (!focusedThread) return currentComposeMode();
  if (focusedThread.meta.state === 'composing') {
    return getDraft(focusedThread.meta.id).mode ?? currentComposeMode();
  }
  return focusedThread.meta.channel === 'claude_code' ? 'claude_code' : 'lucidos';
}

export function effectiveCodingAgentBackend(
  focusedThread: ComposeFocus | undefined,
  selectedAgent: CodingAgent,
): CodingAgent | null | undefined {
  if (effectiveSendMode(focusedThread) !== 'claude_code') return null;
  if (!focusedThread || focusedThread.meta.state === 'composing') return selectedAgent;
  return focusedThread.meta.codingAgent;
}
