import type { CodingAgent } from '../api/types';

export const CODING_AGENT_NAME: Record<CodingAgent, string> = {
  'claude-code': 'Claude Code',
  codex: 'Codex',
  pi: 'Pi',
  copilot: 'Copilot',
};

export const CODING_AGENT_LABEL = 'Coding agent';

export function formatChannel(channel: string): string {
  if (channel === 'claude_code') return CODING_AGENT_LABEL;
  if (channel === 'trigger') return 'Trigger';
  if (channel === 'lucidos' || channel === 'chat') return 'Lucidos';
  if (channel === 'error_unknown_channel') return 'ERROR';
  return channel;
}

export function formatThreadChannelLabel(channel: string, codingAgent?: CodingAgent | null): string {
  if (channel === 'claude_code' && codingAgent) return CODING_AGENT_NAME[codingAgent];
  if (channel === 'lucidos' || channel === 'chat') return 'Lucidos Agent';
  return formatChannel(channel);
}
