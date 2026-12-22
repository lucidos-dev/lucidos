import { describe, it, expect, afterEach, vi } from 'vitest';
import { chatLadder, chatModels, configuredProviders } from '../store';
import { resolveModel, resolveReasoningEffort } from '../composeSelections';
import { currentTriggerModel } from './preferences';
import type { IntelligenceLadder } from '../../api/types';

const getChatLadder = vi.hoisted(() => vi.fn<() => Promise<IntelligenceLadder>>());
const updateModel = vi.hoisted(() => vi.fn<(id: string, body: Record<string, unknown>) => Promise<{ success: boolean }>>(async () => ({ success: true })));
const listModels = vi.hoisted(() => vi.fn(async () => ({ models: [] })));
vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  getChatLadder,
  updateModel: (id: string, body: Record<string, unknown>) => updateModel(id, body),
  listModels: () => listModels(),
}));
import {
  chatModelOptions,
  loadChatLadder,
  rememberProvider,
  saveModelRoutes,
  clampEffortFor,
  isProviderConfigured,
  modelReasoningEfforts,
  parseContextWindow,
  lucidosModelChoices,
  resolvedRoute,
  LUCIDOS_TIER_VOCABULARY,
  buildRoutes,
  routeDrafts,
  groupRegistryModels,
  providerSetupCount,
  addModelProviderOptions,
} from './models';
import { EFFORT_LADDER, modelRows } from '../modelSelection';
import { formatContextWindow } from '../../utils/formatTokens';
import { DEFAULT_CHAT_MODEL, MODELS, PROVIDERS } from '../models';
import { displayModelName } from '../thread-events/exchange';
import type { ModelInfo } from '../../api/types';

function model(
  id: string,
  label: string,
  onChatLadder = true,
  provider = 'anthropic',
  reasoning_efforts?: string[],
): ModelInfo {
  return {
    id,
    label,
    routes: [{ provider, id, reasoning_efforts: reasoning_efforts ?? [] }],
    preferred_provider: null,
    vision: false,
    default_effort: null,
    successor: null,
    sort_order: 0,
    source: 'user',
    on_chat_ladder: onChatLadder,
    created_at: '2026-01-01T00:00:00Z',
  };
}

function dualRouted(
  id: string,
  label: string,
  providers: string[],
  preferred: string | null = null,
): ModelInfo {
  return {
    ...model(id, label),
    routes: providers.map((provider) => ({ provider, id, reasoning_efforts: [] })),
    preferred_provider: preferred,
  };
}

const LOCAL_TIERS = ['none', 'low', 'medium', 'high'];

const ALL_TIERS = ['none', 'low', 'medium', 'high', 'xhigh', 'max'];

afterEach(() => {
  chatModels.value = { status: 'not-loaded' };
  chatLadder.value = { status: 'not-loaded' };
  configuredProviders.value = null;
  getChatLadder.mockReset();
});

describe('loadChatLadder', () => {
  const ladder = (source: string) => ({ source }) as IntelligenceLadder;

  it('shows route-resolved defaults on untouched drafts and triggers', async () => {
    getChatLadder.mockResolvedValue({
      ...ladder('routes'),
      default_rung: { model: 'claude-opus-5-5', effort: 'high' },
      automatic_trigger_model: 'claude-sonnet-5-5',
    } as IntelligenceLadder);
    await loadChatLadder();
    expect(resolveModel('untouched')).toBe('claude-opus-5-5');
    expect(resolveReasoningEffort('untouched')).toBe('high');
    expect(currentTriggerModel()).toBe('claude-sonnet-5-5');
  });

  it('loads the ladder into the shared signal', async () => {
    getChatLadder.mockResolvedValue(ladder('first'));
    await loadChatLadder();
    expect(chatLadder.value).toEqual({ status: 'loaded', data: ladder('first') });
  });

  it('keeps the old ladder shown while it re-reads', async () => {
    getChatLadder.mockResolvedValue(ladder('first'));
    await loadChatLadder();
    let release!: (l: IntelligenceLadder) => void;
    getChatLadder.mockReturnValue(new Promise((resolve) => { release = resolve; }));
    const reread = loadChatLadder();
    expect(chatLadder.value.status).toBe('loaded');
    release(ladder('second'));
    await reread;
    expect(chatLadder.value).toEqual({ status: 'loaded', data: ladder('second') });
  });

  it('records a failed first read', async () => {
    getChatLadder.mockRejectedValue(new Error('down'));
    await loadChatLadder();
    expect(chatLadder.value.status).toBe('failed');
  });

  it('keeps the ladder it has when a re-read fails', async () => {
    getChatLadder.mockResolvedValue(ladder('first'));
    await loadChatLadder();
    getChatLadder.mockRejectedValue(new Error('down'));
    await loadChatLadder();
    expect(chatLadder.value).toEqual({ status: 'loaded', data: ladder('first') });
  });
});

describe('loadChatLadder ordering', () => {
  const ladder = (source: string) => ({ source }) as IntelligenceLadder;

  it('lets a slow older read never overwrite a newer one', async () => {
    let releaseOld!: (l: IntelligenceLadder) => void;
    getChatLadder.mockReturnValueOnce(new Promise((resolve) => { releaseOld = resolve; }));
    const older = loadChatLadder();
    getChatLadder.mockResolvedValueOnce(ladder('newer'));
    await loadChatLadder();
    releaseOld(ladder('older'));
    await older;
    expect(chatLadder.value).toEqual({ status: 'loaded', data: ladder('newer') });
  });
});

describe('chatModelOptions', () => {
  it('falls back to the static MODELS list before the registry loads', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(chatModelOptions()).toBe(MODELS);
    expect(MODELS.some((m) => m.value === 'claude-fable-5-1')).toBe(true);
  });

  it('offers no model a disable migration has retired', () => {
    const retired = [
      'claude-opus-4-8',
      'claude-opus-4-8[1m]',
      'claude-opus-4-7',
      'claude-opus-4-7[1m]',
      'claude-sonnet-4-6',
      'claude-sonnet-4-6[1m]',
      'claude-opus-4-6',
      'claude-opus-4-5@20251101',
      'gpt-5.5',
      'gpt-5.4',
      'gpt-5.3-codex',
      'gpt-5.2-codex',
    ];
    expect(MODELS.filter((m) => retired.includes(m.value))).toEqual([]);
  });

  it('offers a dual-routed model when ANY of its backends is configured', () => {
    const opus = dualRouted(DEFAULT_CHAT_MODEL, 'Opus 5.6', ['vertex', 'anthropic']);
    chatModels.value = { status: 'loaded', data: [opus] };

    configuredProviders.value = ['anthropic'];
    expect(chatModelOptions()).toEqual([{ value: DEFAULT_CHAT_MODEL, label: 'Opus 5.6' }]);
    expect(resolvedRoute(DEFAULT_CHAT_MODEL)?.provider).toBe('anthropic');

    configuredProviders.value = ['vertex', 'anthropic'];
    expect(resolvedRoute(DEFAULT_CHAT_MODEL)?.provider).toBe('vertex');

    configuredProviders.value = [];
    expect(chatModelOptions()).toEqual([]);
  });

  it('names the API route of an unconfigured GPT model, not the plan', () => {
    const gpt = dualRouted('gpt-x', 'GPT X', ['chatgpt-plan', 'openai']);
    chatModels.value = { status: 'loaded', data: [gpt] };

    configuredProviders.value = [];
    expect(resolvedRoute('gpt-x')?.provider).toBe('openai');

    configuredProviders.value = ['chatgpt-plan', 'openai'];
    expect(resolvedRoute('gpt-x')?.provider).toBe('chatgpt-plan');
  });

  it('keeps a model listed when its preferred backend is parked', () => {
    const opus = dualRouted(
      DEFAULT_CHAT_MODEL,
      'Opus 5.6',
      ['vertex', 'anthropic'],
      'anthropic',
    );
    chatModels.value = { status: 'loaded', data: [opus] };
    configuredProviders.value = ['vertex'];

    expect(chatModelOptions()).toEqual([{ value: DEFAULT_CHAT_MODEL, label: 'Opus 5.6' }]);
    expect(resolvedRoute(DEFAULT_CHAT_MODEL)?.provider).toBe('anthropic');
  });

  it('offers the parked backend in a provider step beside the configured one', () => {
    const opus = dualRouted(
      DEFAULT_CHAT_MODEL,
      'Opus 5.6',
      ['vertex', 'anthropic'],
      'anthropic',
    );
    chatModels.value = { status: 'loaded', data: [opus] };
    configuredProviders.value = ['vertex'];

    const [choice] = lucidosModelChoices();
    expect(choice.defaultProvider).toBe('anthropic');
    expect(choice.providers?.map((p) => [p.value, p.configured])).toEqual([
      ['vertex', true],
      ['anthropic', false],
    ]);
    const [row] = modelRows([choice], LUCIDOS_TIER_VOCABULARY);
    expect(row.provider).toBe('anthropic');
    expect(row.providers.map((p) => p.value)).toEqual(['vertex', 'anthropic']);
  });

  it('offers no provider step when only one backend is configured', () => {
    chatModels.value = {
      status: 'loaded',
      data: [dualRouted(DEFAULT_CHAT_MODEL, 'Opus 5.6', ['vertex', 'anthropic'])],
    };
    configuredProviders.value = ['anthropic'];
    const [row] = modelRows(lucidosModelChoices(), LUCIDOS_TIER_VOCABULARY);
    expect(row.provider).toBe('anthropic');
    expect(row.providers).toEqual([]);
  });

  it('offers the default chat model', () => {
    expect(MODELS.some((m) => m.value === DEFAULT_CHAT_MODEL)).toBe(true);
  });

  it('offers current Astra models and not the retired GPT-6 Astra', () => {
    expect(MODELS).toContainEqual({ value: 'gpt-6.3-astra', label: 'GPT-6.3 Astra' });
    expect(MODELS).toContainEqual({ value: 'gpt-6.2-astra', label: 'GPT-6.2 Astra' });
    expect(MODELS.some((m) => m.value === 'gpt-6-astra')).toBe(false);
  });

  it('offers no 1M twin of a model that only runs at 1M', () => {
    for (const twin of ['claude-fable-5-1[1m]', 'claude-opus-5-5[1m]', 'claude-sonnet-5-5[1m]']) {
      expect(MODELS.some((m) => m.value === twin)).toBe(false);
    }
  });

  it('offers Fable 5.2 first and not the retired Fable 5', () => {
    expect(MODELS[0]).toEqual({ value: 'claude-fable-5-2', label: 'Fable 5.2' });
    expect(MODELS.some((m) => m.value.startsWith('claude-fable-5['))).toBe(false);
    expect(MODELS.some((m) => m.value === 'claude-fable-5')).toBe(false);
  });

  it('offers Hydrogen, Neon and Carbon but not the retired Gemini models', () => {
    expect(MODELS.map((m) => m.label)).toEqual(expect.arrayContaining([
      'Gemini 4 Hydrogen', 'Gemini 4 Neon', 'Gemini 4 Carbon',
    ]));
    expect(MODELS.some((m) => ['gemini-3.8-flash', 'gemini-4-argon'].includes(m.value))).toBe(false);
  });

  it('offers Opus 5.6 and not the retired Opus 5', () => {
    expect(MODELS).toContainEqual({ value: DEFAULT_CHAT_MODEL, label: 'Opus 5.6' });
    expect(MODELS.some((m) => m.value === 'claude-opus-5' || m.value === 'claude-opus-5[1m]'))
      .toBe(false);
  });

  it('returns only models on the chat ladder, mapped to {value,label}, when loaded', () => {
    chatModels.value = {
      status: 'loaded',
      data: [model('a', 'A'), model('b', 'B', false), model('c', 'C')],
    };
    expect(chatModelOptions()).toEqual([
      { value: 'a', label: 'A' },
      { value: 'c', label: 'C' },
    ]);
  });

  it('filters to models whose provider is configured', () => {
    chatModels.value = {
      status: 'loaded',
      data: [
        model('gpt', 'GPT', true, 'openai'),
        model('claude-vertex', 'Claude (Vertex)', true, 'vertex'),
        model('glm', 'GLM', true, 'openrouter'),
      ],
    };
    configuredProviders.value = ['openai'];
    expect(chatModelOptions()).toEqual([{ value: 'gpt', label: 'GPT' }]);
  });

  it('does not filter when the configured set is null (mock / older engine)', () => {
    chatModels.value = {
      status: 'loaded',
      data: [model('gpt', 'GPT', true, 'openai'), model('v', 'V', true, 'vertex')],
    };
    configuredProviders.value = null;
    expect(chatModelOptions()).toEqual([
      { value: 'gpt', label: 'GPT' },
      { value: 'v', label: 'V' },
    ]);
  });

  it('hides everything when no provider is configured (empty set)', () => {
    chatModels.value = { status: 'loaded', data: [model('gpt', 'GPT', true, 'openai')] };
    configuredProviders.value = [];
    expect(chatModelOptions()).toEqual([]);
  });
});

describe('modelReasoningEfforts', () => {
  it('returns the registry answer for a loaded model', () => {
    chatModels.value = {
      status: 'loaded',
      data: [model('muse-glimmer:30b-mlx', 'Muse', true, 'local', LOCAL_TIERS)],
    };
    expect(modelReasoningEfforts('muse-glimmer:30b-mlx')).toEqual(LOCAL_TIERS);
  });

  it('cannot answer before the registry loads, or after it fails', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(modelReasoningEfforts('muse-glimmer:30b-mlx')).toBeUndefined();
    chatModels.value = { status: 'loading' };
    expect(modelReasoningEfforts('muse-glimmer:30b-mlx')).toBeUndefined();
    chatModels.value = { status: 'failed', error: 'nope' };
    expect(modelReasoningEfforts('muse-glimmer:30b-mlx')).toBeUndefined();
  });

  it('cannot answer for an id with no row at all', () => {
    chatModels.value = {
      status: 'loaded',
      data: [model('a', 'A', true, 'local', LOCAL_TIERS), model('older', 'Older')],
    };
    expect(modelReasoningEfforts('deleted-model')).toBeUndefined();
    expect(modelReasoningEfforts('older')).toEqual([]);
  });

  it('answers for the route that would serve, not the row', () => {
    chatModels.value = {
      status: 'loaded',
      data: [
        {
          ...model(DEFAULT_CHAT_MODEL, 'Opus 5.6'),
          routes: [
            { provider: 'vertex', id: DEFAULT_CHAT_MODEL, reasoning_efforts: ALL_TIERS },
            {
              provider: 'openrouter',
              id: 'anthropic/claude-opus-5-6',
              reasoning_efforts: LOCAL_TIERS,
            },
          ],
          preferred_provider: 'openrouter',
        },
      ],
    };
    configuredProviders.value = ['vertex', 'openrouter'];
    expect(modelReasoningEfforts(DEFAULT_CHAT_MODEL)).toEqual(LOCAL_TIERS);
  });
});

describe('lucidosModelChoices / clampEffortFor', () => {
  it('offers only what the engine says the model supports', () => {
    chatModels.value = {
      status: 'loaded',
      data: [model('muse-glimmer:30b-mlx', 'Muse', true, 'local', LOCAL_TIERS)],
    };
    const row = lucidosModelChoices().find((c) => c.value === 'muse-glimmer:30b-mlx');
    expect(row?.reasoningEfforts).toEqual(LOCAL_TIERS);
  });

  it('snaps xhigh onto the closest tier a local model supports', () => {
    chatModels.value = {
      status: 'loaded',
      data: [model('muse-glimmer:30b-mlx', 'Muse', true, 'local', LOCAL_TIERS)],
    };
    expect(clampEffortFor('xhigh', 'muse-glimmer:30b-mlx')).toBe('high');
    expect(clampEffortFor('max', 'muse-glimmer:30b-mlx')).toBe('high');
  });

  it('offers the whole ladder when the registry cannot answer', () => {
    chatModels.value = { status: 'not-loaded' };
    const row = lucidosModelChoices('gpt-5.4').find((c) => c.value === 'gpt-5.4');
    expect(row?.reasoningEfforts).toEqual(EFFORT_LADDER);
    expect(clampEffortFor('max', 'gpt-5.4')).toBe('max');
  });
});

describe('isProviderConfigured', () => {
  it('treats every provider as configured when the set is null', () => {
    configuredProviders.value = null;
    expect(isProviderConfigured('vertex')).toBe(true);
    expect(isProviderConfigured('anything')).toBe(true);
  });

  it('matches against the configured set when present', () => {
    configuredProviders.value = ['openai', 'vertex'];
    expect(isProviderConfigured('openai')).toBe(true);
    expect(isProviderConfigured('vertex')).toBe(true);
    expect(isProviderConfigured('anthropic')).toBe(false);
  });
});

describe('parseContextWindow', () => {
  it('treats blank as "infer from the id"', () => {
    expect(parseContextWindow('')).toEqual({ ok: true, value: undefined });
    expect(parseContextWindow('   ')).toEqual({ ok: true, value: undefined });
  });

  it('accepts a positive whole number of tokens', () => {
    expect(parseContextWindow('1048576')).toEqual({ ok: true, value: 1048576 });
    expect(parseContextWindow(' 200000 ')).toEqual({ ok: true, value: 200000 });
  });

  it('rejects non-positive and non-integer values rather than dropping them', () => {
    for (const bad of ['0', '-1', 'abc', '1.5', '1e', '']) {
      if (bad === '') continue;
      expect(parseContextWindow(bad).ok).toBe(false);
    }
  });
});

describe('formatContextWindow', () => {
  it('says "inferred" when the row declares nothing', () => {
    expect(formatContextWindow(null)).toBe('context window: inferred');
  });

  it('abbreviates declared windows to M and k', () => {
    expect(formatContextWindow(1048576)).toBe('context window: 1M');
    expect(formatContextWindow(1000000)).toBe('context window: 1M');
    expect(formatContextWindow(1050000)).toBe('context window: 1.1M');
    expect(formatContextWindow(200000)).toBe('context window: 200k');
    expect(formatContextWindow(512)).toBe('context window: 512');
  });

  it('never prints 1000k, whichever side of a million the value falls', () => {
    expect(formatContextWindow(999_999)).toBe('context window: 1M');
    expect(formatContextWindow(999_400)).toBe('context window: 999k');
  });
});

describe('displayModelName', () => {
  it('keeps labels for retired Gemini pins before the registry loads', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(displayModelName('gemini-3.8-flash')).toBe('Gemini 3.8 Flash');
    expect(displayModelName('gemini-4-argon')).toBe('Gemini 4 Argon');
  });

  it('resolves Fable 5 from the static fallback labels', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(displayModelName('claude-fable-5')).toBe('Fable 5');
  });

  it('tells the two Fable generations apart', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(displayModelName('claude-fable-5-1')).toBe('Fable 5.1');
    expect(displayModelName('claude-fable-5-1[1m]')).toBe('Fable 5.1 (1M)');
  });

  it('tells the two Opus 5 generations apart', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(displayModelName(DEFAULT_CHAT_MODEL)).toBe('Opus 5.6');
    expect(displayModelName('claude-opus-5-6[1m]')).toBe('Opus 5.6 (1M)');
    expect(displayModelName('claude-sonnet-5-6[1m]')).toBe('Sonnet 5.6 (1M)');
    expect(displayModelName('claude-opus-5-5[1m]')).toBe('Opus 5.5 (1M)');
    expect(displayModelName('claude-opus-5[1m]')).toBe('Opus 5 (1M)');
  });

  it('prefers the loaded registry label for a user-added model', () => {
    chatModels.value = { status: 'loaded', data: [model('my-model', 'My Custom Model')] };
    expect(displayModelName('my-model')).toBe('My Custom Model');
  });

  it('falls back to the raw id for an unknown model', () => {
    chatModels.value = { status: 'not-loaded' };
    expect(displayModelName('totally-unknown')).toBe('totally-unknown');
  });
});

describe('the route editor', () => {
  const opus = dualRouted(DEFAULT_CHAT_MODEL, 'Opus 5.6', ['vertex', 'anthropic']);

  it('reads a wire id equal to the model id as blank', () => {
    expect(routeDrafts(opus)).toEqual([
      { provider: 'vertex', id: '', contextWindow: '' },
      { provider: 'anthropic', id: '', contextWindow: '' },
    ]);
  });

  it('a route save with no picked provider leaves the stored one alone, and null clears it', async () => {
    updateModel.mockClear();
    const drafts = [{ provider: 'vertex', id: '', contextWindow: '' }];
    await saveModelRoutes(DEFAULT_CHAT_MODEL, drafts, undefined);
    expect(updateModel.mock.calls[0][1]).not.toHaveProperty('preferred_provider');
    await saveModelRoutes(DEFAULT_CHAT_MODEL, drafts, null);
    expect(updateModel.mock.calls[1][1]).toHaveProperty('preferred_provider', null);
  });

  it('remembers a picked backend on the model row, and writes nothing when it already does', async () => {
    updateModel.mockClear();
    chatModels.value = { status: 'loaded', data: [dualRouted(DEFAULT_CHAT_MODEL, 'Opus 5.6', ['vertex', 'anthropic'])] };
    await rememberProvider(DEFAULT_CHAT_MODEL, 'anthropic');
    expect(updateModel).toHaveBeenCalledWith(DEFAULT_CHAT_MODEL, { preferred_provider: 'anthropic' });
    updateModel.mockClear();
    chatModels.value = { status: 'loaded', data: [dualRouted(DEFAULT_CHAT_MODEL, 'Opus 5.6', ['vertex', 'anthropic'], 'anthropic')] };
    await rememberProvider(DEFAULT_CHAT_MODEL, 'anthropic');
    expect(updateModel).not.toHaveBeenCalled();
  });

  it('sends only what differs from the defaults', () => {
    expect(buildRoutes(DEFAULT_CHAT_MODEL, [
      { provider: 'vertex', id: '', contextWindow: '' },
      { provider: 'openrouter', id: 'anthropic/claude-opus-5-6', contextWindow: '200000' },
    ])).toEqual({
      ok: true,
      routes: [
        { provider: 'vertex' },
        { provider: 'openrouter', id: 'anthropic/claude-opus-5-6', context_window: 200000 },
      ],
    });
  });

  it('names the field that is wrong', () => {
    expect(buildRoutes('m', [])).toEqual({ ok: false, error: 'A model needs at least one route' });
    const doubled = buildRoutes('m', [
      { provider: 'vertex', id: '', contextWindow: '' },
      { provider: 'vertex', id: '', contextWindow: '' },
    ]);
    expect(doubled).toEqual({ ok: false, error: 'Vertex appears twice' });
    const badWindow = buildRoutes('m', [{ provider: 'xai', id: '', contextWindow: 'big' }]);
    expect(badWindow.ok).toBe(false);
  });
});

describe('groupRegistryModels', () => {
  const only = (...configured: string[]) => (p: string) => configured.includes(p);
  const servable = dualRouted('a', 'A', ['vertex', 'openai']);
  const unservable = dualRouted('b', 'B', ['xai']);
  const retiredServable = { ...dualRouted('c', 'C', ['vertex']), successor: 'a' };
  const retiredUnservable = { ...dualRouted('d', 'D', ['xai']), successor: 'a' };
  const all = [servable, unservable, retiredServable, retiredUnservable];

  it('puts each row in exactly one group, Retired winning', () => {
    const groups = groupRegistryModels(all, only('vertex'));
    expect(groups.current).toEqual([servable]);
    expect(groups.needsProvider).toEqual([unservable]);
    expect(groups.retired).toEqual([retiredServable, retiredUnservable]);
  });

  it('is a partition: the union is the input, with no duplicates', () => {
    const groups = groupRegistryModels(all, only('openai'));
    const ids = [...groups.current, ...groups.needsProvider, ...groups.retired].map((m) => m.id);
    expect([...ids].sort()).toEqual(all.map((m) => m.id).sort());
  });

  it('lists no model under Needs a provider when everything counts as configured', () => {
    expect(groupRegistryModels(all, () => true).needsProvider).toEqual([]);
  });
});

describe('providerSetupCount', () => {
  it('is null while the engine has not said', () => {
    expect(providerSetupCount(null)).toBeNull();
  });

  it('counts the model providers that are set up', () => {
    expect(providerSetupCount([])).toBe(0);
    expect(providerSetupCount(['vertex', 'xai'])).toBe(2);
    expect(providerSetupCount(PROVIDERS.map((p) => p.value))).toBe(PROVIDERS.length);
  });

  it('ignores a value outside the model providers', () => {
    expect(providerSetupCount(['typesafe', 'vertex'])).toBe(1);
  });
});

describe('addModelProviderOptions', () => {
  it('offers every provider when the engine has not said', () => {
    expect(addModelProviderOptions(null)).toEqual(PROVIDERS);
  });

  it('offers only the providers that are set up, in registry order', () => {
    expect(addModelProviderOptions(['xai', 'vertex']).map((p) => p.value)).toEqual(['vertex', 'xai']);
  });

  it('offers none when none is set up', () => {
    expect(addModelProviderOptions([])).toEqual([]);
  });
});
