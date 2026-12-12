import type { CodingAgent } from '../api/types';

export const COPILOT_FUSION_MODEL_ID = 'fusion';

const FUSION_TIER_LABELS: Record<string, string> = {
  medium: 'Standard',
  high: 'High',
  max: 'Max',
};

const SINGLE_MODEL_EFFORT_LABELS: Record<string, string> = {
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'Extra high',
  max: 'Max',
};

export function isCopilotFusionModel(
  agent: CodingAgent | null | undefined,
  model: string | null | undefined,
): boolean {
  if (agent !== 'copilot') return false;
  return !model || model === 'default' || model === COPILOT_FUSION_MODEL_ID;
}

export function displayAgentEffort(
  agent: CodingAgent | null | undefined,
  model: string | null | undefined,
  effort: string,
): string {
  if (isCopilotFusionModel(agent, model)) {
    return FUSION_TIER_LABELS[effort] ?? effort;
  }
  return effort;
}

export function copilotTierLabel(
  agent: CodingAgent | null | undefined,
  model: string | null | undefined,
  effort: string,
  fallback: string,
): string {
  if (agent !== 'copilot') return fallback;
  if (isCopilotFusionModel(agent, model)) {
    return FUSION_TIER_LABELS[effort] ?? fallback;
  }
  return SINGLE_MODEL_EFFORT_LABELS[effort] ?? fallback;
}
