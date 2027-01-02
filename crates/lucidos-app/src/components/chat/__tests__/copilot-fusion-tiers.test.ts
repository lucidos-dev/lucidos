import { describe, expect, it } from 'vitest';
import { copilotTierLabel, displayAgentEffort } from '../../../store/copilotFusion';
import { modelRows, type ModelChoice, type TierChoice } from '../../../store/modelSelection';
import { rungListRows } from '../rungRows';
import { shownRung } from '../rungControlParts';
import { offLadderDefault } from '../../settings/IntelligencePage';
import type { IntelligenceLadder } from '../../../api/types';

describe('Copilot Fusion tier labels', () => {
  it('maps medium/high/max to Standard/High/Max for Copilot Fusion and empty/default Copilot models', () => {
    for (const model of ['fusion', '', 'default', null, undefined]) {
      expect(displayAgentEffort('copilot', model, 'medium')).toBe('Standard');
      expect(displayAgentEffort('copilot', model, 'high')).toBe('High');
      expect(displayAgentEffort('copilot', model, 'max')).toBe('Max');
    }
  });

  it('keeps single Copilot models on normal effort labels', () => {
    expect(displayAgentEffort('copilot', 'gpt-6.2-sol', 'medium')).toBe('medium');
    expect(copilotTierLabel('copilot', 'gpt-6.2-sol', 'low', 'low')).toBe('Low');
    expect(copilotTierLabel('copilot', 'gpt-6.2-sol', 'medium', 'medium')).toBe('Medium');
    expect(copilotTierLabel('copilot', 'gpt-6.2-sol', 'high', 'high')).toBe('High');
    expect(copilotTierLabel('copilot', 'gpt-6.2-sol', 'xhigh', 'xhigh')).toBe('Extra high');
    expect(copilotTierLabel('copilot', 'gpt-6.2-sol', 'max', 'max')).toBe('Max');
  });

  it('leaves non-Copilot agents untouched', () => {
    expect(displayAgentEffort('claude-code', 'fusion', 'medium')).toBe('medium');
    expect(copilotTierLabel('codex', 'fusion', 'medium', 'Medium')).toBe('Medium');
  });

  it('renders Standard/High/Max in modelRows for Fusion while keeping canonical wire values', () => {
    const vocabulary: TierChoice[] = [
      { value: 'low', label: 'low' },
      { value: 'medium', label: 'medium' },
      { value: 'high', label: 'high' },
      { value: 'xhigh', label: 'xhigh' },
      { value: 'max', label: 'max' },
    ];
    const models: ModelChoice[] = [
      {
        value: 'fusion',
        label: 'Copilot Fusion',
        reasoningEfforts: ['medium', 'high', 'max'],
        tierLabel: (effort, fallback) => copilotTierLabel('copilot', 'fusion', effort, fallback),
      },
      {
        value: 'gpt-6.2-sol',
        label: 'GPT-6.2 Sol',
        reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'],
        tierLabel: (effort, fallback) => copilotTierLabel('copilot', 'gpt-6.2-sol', effort, fallback),
      },
    ];

    const rows = modelRows(models, vocabulary);
    expect(rows[0].tiers).toEqual([
      { value: 'medium', label: 'Standard' },
      { value: 'high', label: 'High' },
      { value: 'max', label: 'Max' },
    ]);
    expect(rows[1].tiers).toEqual([
      { value: 'low', label: 'Low' },
      { value: 'medium', label: 'Medium' },
      { value: 'high', label: 'High' },
      { value: 'xhigh', label: 'Extra high' },
      { value: 'max', label: 'Max' },
    ]);
  });

  it('renders Fusion tier labels in rungListRows and shownRung while preserving wire values', () => {
    const effortLabel = (model: string, effort: string) => displayAgentEffort('copilot', model, effort);
    const options = [
      { value: 'fusion', label: 'Copilot Fusion', description: '', reasoning_efforts: ['medium', 'high', 'max'] },
      { value: 'gpt-6.2-sol', label: 'GPT-6.2 Sol', description: '', reasoning_efforts: ['medium', 'high'] },
    ];
    const rungs = [
      { model: 'fusion', effort: 'medium', label: 'Copilot Fusion', estimated: true, intelligence: null, cost: null, time: null },
      { model: 'fusion', effort: 'high', label: 'Copilot Fusion', estimated: true, intelligence: null, cost: null, time: null },
      { model: 'fusion', effort: 'max', label: 'Copilot Fusion', estimated: true, intelligence: null, cost: null, time: null },
      { model: 'gpt-6.2-sol', effort: 'medium', label: 'GPT-6.2 Sol', estimated: true, intelligence: null, cost: null, time: null },
    ];

    const list = rungListRows({
      rungs,
      options,
      model: 'fusion',
      effort: 'medium',
      modelLabel: (m) => m,
      effortLabel,
      defaultPair: { model: 'fusion', effort: 'medium' },
    });
    expect(list.current).toBe('fusion|medium');
    expect(list.rows.slice(0, 4).map((r) => ({ value: r.value, label: r.label }))).toEqual([
      { value: 'fusion|medium', label: 'Copilot Fusion · Standard' },
      { value: 'fusion|high', label: 'Copilot Fusion · High' },
      { value: 'fusion|max', label: 'Copilot Fusion · Max' },
      { value: 'gpt-6.2-sol|medium', label: 'GPT-6.2 Sol · medium' },
    ]);

    const face = shownRung({
      loaded: true,
      rungs,
      options,
      model: 'fusion',
      effort: 'medium',
      defaultPair: { model: 'fusion', effort: 'medium' },
      agentName: 'Copilot',
      modelLabel: (m) => m,
      effortLabel,
    });
    expect(face?.name).toBe('Copilot Fusion');
    expect(face?.effort).toBe('Standard');
  });

  it('formats off-ladder Copilot Fusion default on IntelligencePage with Standard/High/Max', () => {
    const ladder: IntelligenceLadder = {
      surface: 'copilot',
      source: 'custom',
      customised: true,
      estimated: '2026-12-09',
      climbs: true,
      reference: null,
      long_prompt_share: null,
      default_rung: { model: 'fusion', effort: 'medium' },
      shipped_rungs: [],
      rungs: [
        { model: 'fusion', effort: 'medium', label: 'Copilot Fusion', on: false, is_default: false, estimated: true, intelligence: null, cost: null, time: null },
      ],
    };
    expect(offLadderDefault(ladder)).toBe('Default: Copilot Fusion · Standard, not on the ladder.');
  });
});
