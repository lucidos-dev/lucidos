import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import type { IntelligenceLadder, LadderSurface, ServedIntelligenceRung, IntelligenceRung } from '../../api/types';
import { displayAgentEffort } from '../../store/copilotFusion';
import { EFFORT_LADDER } from '../../store/modelSelection';

export const LADDER_SURFACES: readonly { surface: LadderSurface; name: string }[] = [
  { surface: 'chat', name: 'Lucidos Agent' },
  ...AGENT_CATALOG.map((agent) => ({
    surface: agent.id,
    name: agent.displayName,
  })),
];

export type DisplayedLadderSurface = LadderSurface;

export const LADDER_STATUSES = ['On', 'Off', 'All'] as const;
export type LadderStatus = typeof LADDER_STATUSES[number];

export interface IndexedLadderRow {
  rung: ServedIntelligenceRung;
  index: number;
}

export function ladderEffort(surface: LadderSurface, model: string, effort: string): string {
  return displayAgentEffort(surface === 'copilot' ? 'copilot' : null, model, effort);
}

export function matchLadderRows(ladder: IntelligenceLadder, query: string, effort: string) {
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  const match: Record<LadderStatus, IndexedLadderRow[]> = { On: [], Off: [], All: [] };
  ladder.rungs.forEach((rung, index) => {
    if (effort && rung.effort !== effort) return;
    const haystack = `${rung.label} ${rung.model} ${rung.model_group ?? ''} ${rung.effort} ${ladderEffort(ladder.surface, rung.model, rung.effort)}`.toLowerCase();
    if (!terms.every(term => haystack.includes(term))) return;
    const row = { rung, index };
    match[rung.on ? 'On' : 'Off'].push(row);
    match.All.push(row);
  });
  return match;
}

function effortOrder(effort: string): number {
  const index = EFFORT_LADDER.indexOf(effort);
  return index < 0 ? EFFORT_LADDER.length : index;
}

export function ladderEffortFilterOptions(rungs: readonly ServedIntelligenceRung[]) {
  const efforts = [...new Set(rungs.map(row => row.effort))];
  efforts.sort((a, b) => effortOrder(a) - effortOrder(b) || a.localeCompare(b));
  return [{ value: '', label: 'Effort: Any' }, ...efforts.map(value => ({ value, label: `Effort: ${value}` }))];
}

export function groupLadderRows(rows: readonly IndexedLadderRow[]) {
  const groups = new Map<string, { model: string; label: string; rows: IndexedLadderRow[] }>();
  for (const row of rows) {
    const { model, model_group, label } = row.rung;
    const key = model_group ?? model;
    const group = groups.get(key);
    if (group) {
      group.rows.push(row);
      if (!model_group) group.label = label;
    } else {
      groups.set(key, { model: key, label, rows: [row] });
    }
  }
  return [...groups.values()].sort((a, b) => a.label.localeCompare(b.label) || a.model.localeCompare(b.model))
    .map(group => ({ ...group, rows: group.rows.sort((a, b) => effortOrder(a.rung.effort) - effortOrder(b.rung.effort)) }));
}

export function ladderAnchor(surface: LadderSurface): string {
  return `intelligence:ladder-${surface}`;
}

export const KEEP_PRICES_CURRENT_SLUG = 'keep-prices-current';

export const KEEP_PRICES_CURRENT_CRON = {
  daily: '0 0 9 * * *',
  weekly: '0 0 9 * * 1',
} as const;

export type PriceCheckCadence = keyof typeof KEEP_PRICES_CURRENT_CRON;

export function keepPricesCurrentTrigger(cadence: PriceCheckCadence) {
  return {
    name: 'Keep prices current',
    slug: KEEP_PRICES_CURRENT_SLUG,
    run: {
      type: 'intent' as const,
      intent: 'Keep the model prices in the price table current, and tell me when a price changes.',
    },
    cron_expressions: [KEEP_PRICES_CURRENT_CRON[cadence]],
  };
}

function pairValue(pairs: readonly IntelligenceRung[]): string {
  return pairs.map((p) => `${p.model}=${p.effort}`).join(', ');
}

export function ladderOverride(rungs: readonly ServedIntelligenceRung[], shipped: readonly IntelligenceRung[]): string | null {
  const value = pairValue(rungs.filter((r) => r.on));
  return value === pairValue(shipped) ? null : value;
}

export function movedRung(rungs: readonly ServedIntelligenceRung[], index: number, step: -1 | 1): ServedIntelligenceRung[] | null {
  let target = index + step;
  while (target >= 0 && target < rungs.length && !rungs[target].on) target += step;
  if (!rungs[index].on || target < 0 || target >= rungs.length) return null;
  const next = [...rungs];
  [next[index], next[target]] = [next[target], next[index]];
  return next;
}

export function draggedRung(rungs: readonly ServedIntelligenceRung[], from: number, to: number): ServedIntelligenceRung[] | null {
  const step = to > from ? 1 : -1;
  let current: ServedIntelligenceRung[] | null = null;
  let at = from;
  while (step > 0 ? at < to : at > to) {
    const next = movedRung(current ?? rungs, at, step);
    if (!next) break;
    current = next;
    at = next.findIndex((r) => r.model === rungs[from].model && r.effort === rungs[from].effort);
  }
  return current;
}

export function toggledRung(rungs: readonly ServedIntelligenceRung[], index: number): ServedIntelligenceRung[] {
  return rungs.map((r, i) => (i === index && !r.is_default ? { ...r, on: !r.on } : r));
}

export function percent(share: number): number {
  return Math.round(share * 100);
}

export function starredLadder(ladder: IntelligenceLadder, pick: ServedIntelligenceRung): IntelligenceLadder {
  const { model, effort } = pick;
  return {
    ...ladder,
    default_rung: { model, effort },
    rungs: ladder.rungs.map((rung) => {
      const is_default = rung.model === model && rung.effort === effort;
      return { ...rung, is_default, on: rung.on || is_default };
    }),
  };
}
