import type { CodingAgent } from '../../api/types';
import { ClaudeIcon, CodexIcon, CopilotIcon, PiIcon } from './icons';
import { LucidosGlyph } from './LucidosMark';
import { CategoryIcon } from './CategoryIcon';
import type { ComponentChild } from 'preact';

const AGENT_ICONS: Record<CodingAgent, () => ComponentChild> = {
  'claude-code': () => <ClaudeIcon />,
  codex: () => <CodexIcon />,
  pi: () => <PiIcon />,
  copilot: () => <CopilotIcon />,
};

export function codingAgentIcon(agent: CodingAgent): ComponentChild {
  return AGENT_ICONS[agent]();
}

export function CodingAgentIcon({ agent }: { agent: CodingAgent }) {
  return codingAgentIcon(agent);
}

export function ThreadTypeIcon({ channel, codingAgent, size = '1rem' }: {
  channel: string;
  codingAgent?: CodingAgent | null;
  size?: string;
}) {
  if (channel === 'claude_code') {
    return codingAgent ? <CodingAgentIcon agent={codingAgent} /> : null;
  }
  if (channel === 'trigger') return <CategoryIcon category="triggers" />;
  return <LucidosGlyph size={size} />;
}
