import { AGENT_CATALOG, type RegisteredAgentId } from '@lucidos/agent-catalog';
import {
  PREF_CHAT_MODEL,
  PREF_CHAT_REASONING_EFFORTS,
  PREF_INTELLIGENCE_LADDER_CHAT,
  PREF_LONG_PROMPT_SHARE,
} from '@lucidos/preference-catalog';
import type { CodingAgentLadderSurface } from '../api/types';
import { gapRefreshedVersion } from './eventGap';

type AssertExact<A, B> = [A] extends [B] ? ([B] extends [A] ? true : never) : never;
const _CATALOG_MATCHES_LADDER_SURFACES: AssertExact<
  RegisteredAgentId,
  CodingAgentLadderSurface
> = true;
void _CATALOG_MATCHES_LADDER_SURFACES;

export const LADDER_PREFS = Object.fromEntries(
  AGENT_CATALOG.map((agent) => [
    agent.id,
    {
      ladder: agent.prefs.ladder,
      model: agent.prefs.defaultModel,
      effort: agent.prefs.defaultEffort,
      version: gapRefreshedVersion(),
    },
  ]),
) as Record<CodingAgentLadderSurface, {
  ladder: string;
  model: string;
  effort: string;
  version: ReturnType<typeof gapRefreshedVersion>;
}>;

export const CHAT_LADDER_PREF = PREF_INTELLIGENCE_LADDER_CHAT.key;

export const CHAT_DEFAULT_PREFS = [PREF_CHAT_MODEL.key, PREF_CHAT_REASONING_EFFORTS.key] as const;

export const LONG_PROMPT_SHARE_PREF = PREF_LONG_PROMPT_SHARE.key;
