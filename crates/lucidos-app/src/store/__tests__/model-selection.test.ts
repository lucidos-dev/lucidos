import { describe, expect, it } from 'vitest';
import reasoning from '../../../../lucidos-events/src/llm/reasoning.rs?raw';
import providerKind from '../../../../lucidos-capabilities/src/provider.rs?raw';
import { PROVIDERS } from '../modelProviders';
import { handlerBody, stripComments } from './sourceScan';
import {
  clampToOffered,
  EFFORT_LADDER,
  decodePair,
  filterModelRows,
  encodePair,
  formatPair,
  modelRows,
  pairLabelOf,
  tiersOf,
  lucidosTiers,
  tierOptions,
  type ModelChoice,
  type TierChoice,
} from '../modelSelection';
import { useModelSelection, type ModelSelectionPatch } from '../../hooks/useModelSelection';

const LUCIDOS: TierChoice[] = [
  { value: 'none', label: 'Off' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Med' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'X-High' },
  { value: 'max', label: 'Max' },
];

const CODING_AGENT: TierChoice[] = [
  { value: 'low', label: 'Low', description: 'Minimal thinking' },
  { value: 'medium', label: 'Medium', description: 'Balanced' },
  { value: 'high', label: 'High', description: 'Deep' },
  { value: 'xhigh', label: 'Extra High', description: 'Deeper' },
  { value: 'max', label: 'Max', description: 'Maximum' },
];

const CODEX_MODELS: ModelChoice[] = [
  { value: 'default', label: 'Default', reasoningEfforts: ['low', 'medium', 'high', 'xhigh'] },
  {
    value: 'gpt-5.6-sol',
    label: 'GPT-5.6 Sol',
    reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'],
  },
  { value: 'gpt-5.5', label: 'GPT-5.5', reasoningEfforts: ['low', 'medium', 'high', 'xhigh'] },
];

describe('tierOptions', () => {
  it('narrows a surface vocabulary to what the model accepts', () => {
    expect(tierOptions(['low', 'high'], LUCIDOS).map((t) => t.value)).toEqual(['low', 'high']);
  });

  it('keeps the surface labels rather than deriving them', () => {
    expect(tierOptions(['medium'], LUCIDOS)[0].label).toBe('Med');
    expect(tierOptions(['medium'], CODING_AGENT)[0].label).toBe('Medium');
  });

  it('is empty for a model with no tiers, which renders no effort control', () => {
    expect(tierOptions([], LUCIDOS)).toEqual([]);
  });
});

it('offers the complete vocabulary of Rust provider names', () => {
  const body = handlerBody(providerKind, 'pub const fn as_str(');
  const names = [...body.matchAll(/Self::\w+\s*=>\s*"([^"]+)"/g)].map(([, name]) => name);
  expect(PROVIDERS.map(({ value }) => value).sort()).toEqual(names.sort());
});

it('measures effort distances in the same ladder order as Rust', () => {
  const ladder = /pub const EFFORT_LADDER:[^=]+?=\s*&\[([^;]+)\];/.exec(stripComments(reasoning))?.[1];
  expect(ladder).toBeDefined();
  expect(EFFORT_LADDER).toEqual([...ladder!.matchAll(/"([^"]+)"/g)].map(([, effort]) => effort));
});

describe('clampToOffered', () => {
  it('leaves a supported tier alone', () => {
    expect(clampToOffered('high', LUCIDOS)).toBe('high');
  });

  it('breaks a tie toward the higher tier', () => {
    const budgetPath = tierOptions(['none', 'low', 'medium', 'high', 'max'], LUCIDOS);
    expect(clampToOffered('xhigh', budgetPath)).toBe('max');
  });

  it('takes the genuinely nearest tier even when that is lower', () => {
    const gemini = tierOptions(['none', 'low', 'medium', 'high'], LUCIDOS);
    expect(clampToOffered('max', gemini)).toBe('high');
  });

  it('caps a coding-agent model that does not accept max', () => {
    expect(clampToOffered('max', tierOptions(CODEX_MODELS[2].reasoningEfforts, CODING_AGENT)))
      .toBe('xhigh');
  });

  it('keeps persistent when offered and falls back to max when switching off Astra', () => {
    const astra = [...CODING_AGENT, { value: 'persistent', label: 'Persistent' }];
    const otherCodexModel = tierOptions(CODEX_MODELS[1].reasoningEfforts, astra);
    expect(clampToOffered('persistent', astra)).toBe('persistent');
    expect(clampToOffered('persistent', otherCodexModel)).toBe('max');
    expect(clampToOffered('none', astra)).toBe('low');
  });

  it('answers nothing when nothing is selected yet', () => {
    expect(clampToOffered(null, CODING_AGENT)).toBeNull();
  });

  it('answers nothing when the model has no tiers', () => {
    expect(clampToOffered('high', [])).toBeNull();
  });

  it('takes the top offered tier for a value off the ladder', () => {
    expect(clampToOffered('ultra', tierOptions(['low', 'medium'], LUCIDOS))).toBe('medium');
  });
});

describe('tiersOf', () => {
  it('reads the tiers off the served model row', () => {
    expect(tiersOf(CODEX_MODELS, 'gpt-5.6-sol')).toContain('max');
    expect(tiersOf(CODEX_MODELS, 'gpt-5.5')).not.toContain('max');
  });

  it('offers nothing for a model with no row', () => {
    expect(tiersOf(CODEX_MODELS, 'gpt-9')).toEqual([]);
    expect(tiersOf(CODEX_MODELS, null)).toEqual([]);
  });
});

describe('lucidosTiers', () => {
  it('uses the registry answer when there is one', () => {
    expect(lucidosTiers(['none', 'low', 'medium', 'high']))
      .toEqual(['none', 'low', 'medium', 'high']);
  });

  it('offers the whole ladder before the registry loads', () => {
    expect(lucidosTiers()).toEqual(EFFORT_LADDER);
  });
});

function selectionFor(models: ModelChoice[], vocabulary: TierChoice[], model: string | null, effort: string | null) {
  const patches: ModelSelectionPatch[] = [];
  const selection = useModelSelection({
    models,
    vocabulary,
    model,
    effort,
    onChange: (p) => patches.push(p),
  });
  return { selection, patches };
}

describe('modelRows', () => {
  it('offers one row per model, carrying the tiers it accepts', () => {
    const rows = modelRows([CODEX_MODELS[2]], CODING_AGENT);
    expect(rows.map((r) => r.value)).toEqual(['gpt-5.5']);
    expect(rows[0].tiers.map((t) => t.value)).toEqual(['low', 'medium', 'high', 'xhigh']);
  });

  it('offers no tier the model rejects', () => {
    const rows = modelRows([CODEX_MODELS[2]], CODING_AGENT);
    expect(rows[0].tiers.some((t) => t.value === 'max')).toBe(false);
  });

  it('leaves a model with no tiers with no second step', () => {
    const rows = modelRows(
      [{ value: 'imagen-4', label: 'Imagen 4', reasoningEfforts: [] }],
      LUCIDOS,
    );
    expect(rows).toEqual([{
      value: 'imagen-4', label: 'Imagen 4', description: undefined, tiers: [],
      provider: null, providerLabel: null, providers: [],
    }]);
  });

  it('keeps the model description for the row that shows it', () => {
    const rows = modelRows(
      [{ value: 'gpt-5.5', label: 'GPT-5.5', description: 'Fast', reasoningEfforts: ['low'] }],
      CODING_AGENT,
    );
    expect(rows[0].description).toBe('Fast');
  });
});

describe('filterModelRows', () => {
  const ROWS = modelRows(CODEX_MODELS, CODING_AGENT);

  it('returns everything for an empty query', () => {
    expect(filterModelRows(ROWS, '   ')).toEqual([...ROWS]);
  });

  it('narrows to one model by its name', () => {
    expect(filterModelRows(ROWS, 'sol').map((r) => r.value)).toEqual(['gpt-5.6-sol']);
  });

  it('takes every term, so two words narrow together', () => {
    expect(filterModelRows(ROWS, 'gpt 5.6').map((r) => r.value)).toEqual(['gpt-5.6-sol']);
  });

  it('never matches a tier, which is the NEXT step', () => {
    expect(filterModelRows(ROWS, 'max')).toEqual([]);
  });

  it('keeps a tierless model, which is a whole selection on its own', () => {
    const rows = modelRows(
      [{ value: 'imagen-4', label: 'Imagen 4', reasoningEfforts: [] }],
      LUCIDOS,
    );
    expect(filterModelRows(rows, 'imagen').map((r) => r.value)).toEqual(['imagen-4']);
  });

  it('answers nothing when nothing matches', () => {
    expect(filterModelRows(ROWS, 'nonesuch')).toEqual([]);
  });
});

describe('pairLabelOf', () => {
  const ROWS = modelRows(CODEX_MODELS, CODING_AGENT);

  it('reads an encoded pair as both halves', () => {
    expect(pairLabelOf(ROWS, 'gpt-5.5|xhigh')).toBe('GPT-5.5 \u00b7 Extra High');
  });

  it('reads a tierless selection as the model alone', () => {
    const rows = modelRows(
      [{ value: 'imagen-4', label: 'Imagen 4', reasoningEfforts: [] }],
      LUCIDOS,
    );
    expect(pairLabelOf(rows, 'imagen-4|')).toBe('Imagen 4');
  });

  it('falls back to the raw halves for a model the rows no longer list', () => {
    expect(pairLabelOf(ROWS, 'gpt-9|high')).toBe('gpt-9 \u00b7 high');
  });
});

describe('encodePair / decodePair', () => {
  it('round-trips a pair', () => {
    expect(decodePair(encodePair('gpt-5.5', 'high'))).toEqual({ model: 'gpt-5.5', effort: 'high' });
  });

  it('keeps the separator outside the model-id and effort alphabets', () => {
    const model = 'vendor/model-1.0@region[1m]:route';
    const separator = encodePair('', null);
    expect(separator).toHaveLength(1);
    expect(model).not.toContain(separator);
    for (const effort of EFFORT_LADDER) expect(effort).not.toContain(separator);
    expect(decodePair(encodePair(model, 'high'))).toEqual({ model, effort: 'high' });
  });

  it('round-trips a model id that carries the separator', () => {
    const odd = 'weird|model';
    expect(decodePair(encodePair(odd, 'low'))).toEqual({ model: odd, effort: 'low' });
  });

  it('reads a tierless model as a whole selection', () => {
    expect(decodePair(encodePair('imagen-4', null))).toEqual({ model: 'imagen-4', effort: null });
  });

  it('round-trips a TIERLESS id that carries the separator', () => {
    expect(decodePair(encodePair('weird|model', null)))
      .toEqual({ model: 'weird|model', effort: null });
  });

  it('never encodes a tierless model onto a real pair', () => {
    expect(encodePair('weird|model', null)).not.toBe(encodePair('weird', 'model'));
  });

  it('reads a value with no separator as a bare model', () => {
    expect(decodePair('imagen-4')).toEqual({ model: 'imagen-4', effort: null });
  });
});

describe('formatPair', () => {
  it('joins the two halves', () => {
    expect(formatPair('Opus 5 (1M)', 'X-High')).toBe('Opus 5 (1M) \u00b7 X-High');
  });

  it('leaves no trailing separator when the model has no tiers', () => {
    expect(formatPair('Imagen 4', null)).toBe('Imagen 4');
  });
});

describe('useModelSelection', () => {
  it('reports both halves in one patch, so nothing can be half-applied', () => {
    const { selection, patches } = selectionFor(CODEX_MODELS, CODING_AGENT, 'gpt-5.6-sol', 'max');
    selection.pick('gpt-5.5|xhigh');
    expect(patches).toEqual([{ model: 'gpt-5.5', reasoningEffort: 'xhigh', provider: null }]);
  });

  it('reports a tierless model with no effort at all', () => {
    const imageModels: ModelChoice[] = [
      { value: 'imagen-4', label: 'Imagen 4', reasoningEfforts: [] },
      { value: 'gpt-image-2', label: 'GPT Image 2', reasoningEfforts: [] },
    ];
    const { selection, patches } = selectionFor(imageModels, LUCIDOS, 'imagen-4', null);
    selection.pick('gpt-image-2|');
    expect(patches).toEqual([{ model: 'gpt-image-2', reasoningEffort: null, provider: null }]);
  });

  it('renders one row and no tiers when the model has none', () => {
    const imageModels: ModelChoice[] = [{ value: 'imagen-4', label: 'Imagen 4', reasoningEfforts: [] }];
    const { selection } = selectionFor(imageModels, LUCIDOS, 'imagen-4', 'high');
    expect(selection.rows.map((r) => r.value)).toEqual(['imagen-4']);
    expect(selection.rows[0].tiers).toEqual([]);
    expect(selection.effort).toBeNull();
    expect(selection.value).toBe('imagen-4|');
  });

  it('shows the clamp rather than the stored tier when the model dropped it', () => {
    const { selection } = selectionFor(CODEX_MODELS, CODING_AGENT, 'gpt-5.5', 'max');
    expect(selection.effort).toBe('xhigh');
    expect(selection.value).toBe('gpt-5.5|xhigh');
    expect(selection.label).toBe('GPT-5.5 \u00b7 Extra High');
  });

  it('labels an unlisted model by its id rather than blank', () => {
    const { selection } = selectionFor(CODEX_MODELS, CODING_AGENT, 'gpt-9', null);
    expect(selection.label).toBe('gpt-9');
  });

  it('names no tier in force with the surface label, only when tiers exist', () => {
    const select = (model: string) => useModelSelection({
      models: CODEX_MODELS,
      vocabulary: CODING_AGENT,
      model,
      effort: null,
      unsetEffortLabel: 'Provider default',
      onChange: () => {},
    });
    expect(select('gpt-5.5').label).toBe('GPT-5.5 · Provider default');
    expect(select('gpt-5.5').effort).toBeNull();
    expect(selectionFor(CODEX_MODELS, CODING_AGENT, 'gpt-5.5', null).selection.label).toBe('GPT-5.5');
  });

  it('opens each model on its own tier', () => {
    const selection = useModelSelection({
      models: CODEX_MODELS,
      vocabulary: CODING_AGENT,
      model: 'gpt-5.5',
      effort: 'high',
      effortFor: (model) => (model === 'gpt-5.6-sol' ? 'max' : null),
      onChange: () => {},
    });
    expect(selection.effortFor('gpt-5.6-sol')).toBe('max');
    expect(selection.effortFor('gpt-5.5')).toBe('high');
    expect(selection.effortFor('default')).toBeNull();
  });
});

function dualRouted(configured: Record<string, boolean>, defaultProvider: string): ModelChoice {
  return {
    value: 'claude-opus-5-5',
    label: 'Opus 5.5',
    reasoningEfforts: ['low', 'high', 'xhigh'],
    providers: [
      { value: 'vertex', label: 'Vertex', configured: configured.vertex, reasoningEfforts: ['low', 'high', 'xhigh'] },
      { value: 'openrouter', label: 'OpenRouter', configured: configured.openrouter, reasoningEfforts: ['low', 'high'] },
    ],
    defaultProvider,
  };
}

describe('the provider step', () => {
  it('appears only when there is a real choice of backend', () => {
    const one = modelRows([dualRouted({ vertex: true, openrouter: false }, 'vertex')], LUCIDOS);
    expect(one[0].providers).toEqual([]);
    const two = modelRows([dualRouted({ vertex: true, openrouter: true }, 'vertex')], LUCIDOS);
    expect(two[0].providers.map((p) => p.value)).toEqual(['vertex', 'openrouter']);
  });

  it('appears when the backend in force is parked, so a refusal stays fixable', () => {
    const rows = modelRows([dualRouted({ vertex: false, openrouter: true }, 'vertex')], LUCIDOS);
    expect(rows[0].provider).toBe('vertex');
    expect(rows[0].providers.find((p) => p.value === 'vertex')?.configured).toBe(false);
  });

  it("draws the tiers of the backend in force, not the model's", () => {
    const model = dualRouted({ vertex: true, openrouter: true }, 'vertex');
    const onPick = modelRows([model], LUCIDOS, () => 'openrouter');
    expect(onPick[0].provider).toBe('openrouter');
    expect(onPick[0].tiers.map((t) => t.value)).toEqual(['low', 'high']);
  });

  it("ignores a pick for a backend the model does not have", () => {
    const model = dualRouted({ vertex: true, openrouter: true }, 'vertex');
    const rows = modelRows([model], LUCIDOS, () => 'xai');
    expect(rows[0].provider).toBe('vertex');
  });

  it('names the backend in the selection label and reports it on a pick', () => {
    const model = dualRouted({ vertex: true, openrouter: true }, 'vertex');
    const patches: ModelSelectionPatch[] = [];
    const selection = useModelSelection({
      models: [model], vocabulary: LUCIDOS, model: model.value, effort: 'xhigh',
      providerFor: () => 'openrouter', onChange: (p) => patches.push(p),
    });
    expect(selection.effort).toBe('high');
    expect(selection.label).toBe('Opus 5.5 · High · OpenRouter');
    selection.pick('claude-opus-5-5|low', 'vertex');
    expect(patches).toEqual([{ model: 'claude-opus-5-5', reasoningEffort: 'low', provider: 'vertex' }]);
    expect(pairLabelOf(selection.rows, 'claude-opus-5-5|low', 'vertex')).toBe('Opus 5.5 · Low · Vertex');
  });

  it('names the backend even when there is no choice to make', () => {
    const model = dualRouted({ vertex: true, openrouter: false }, 'vertex');
    const selection = useModelSelection({
      models: [model], vocabulary: LUCIDOS, model: model.value, effort: 'high',
      onChange: () => {},
    });
    expect(selection.rows[0].providers).toEqual([]);
    expect(selection.label).toBe('Opus 5.5 · High · Vertex');
    expect(selection.rows[0].description).toBe('Vertex');
    const described = modelRows([{ ...model, description: 'Fast' }], LUCIDOS);
    expect(described[0].description).toBe('Fast · Vertex');
  });

  it('names no backend on a surface that has none', () => {
    expect(formatPair('Opus 5.5', 'High', null)).toBe('Opus 5.5 · High');
  });

  it('names a selected model no row offers through labelFor', () => {
    const offered = { value: 'opus', label: 'Opus 5.5', description: '', reasoningEfforts: ['high'] };
    const named = useModelSelection({
      models: [offered], vocabulary: LUCIDOS, model: 'claude-opus-5@default', effort: null,
      labelFor: (id) => (id === 'claude-opus-5@default' ? 'Opus 5' : id), onChange: () => {},
    });
    expect(named.label).toBe('Opus 5');
    const bare = useModelSelection({
      models: [offered], vocabulary: LUCIDOS, model: 'claude-opus-5@default', effort: null,
      onChange: () => {},
    });
    expect(bare.label).toBe('claude-opus-5@default');
  });
});
