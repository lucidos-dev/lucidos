// @vitest-environment jsdom
import { beforeAll, describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render } from 'preact';
import type { CodingAgentCommandsResponse } from '../../../api/client';
import type { CodingAgent } from '../../../api/types';
import {
  composeSelections,
  getComposeSelectionOverride,
  patchComposeSelection,
} from '../../../store/composeSelections';

const responses: Record<CodingAgent, CodingAgentCommandsResponse> = {
  'claude-code': {
    control_commands: [{
      subtype: 'set_model',
      label: 'Model',
      params: [{
        key: 'model',
        options: [
          { value: 'default', label: 'Default (recommended)', description: '' },
          { value: 'claude-opus-5-5', label: 'Opus 5.5', description: '', reasoning_efforts: ['medium', 'high'] },
        ],
      }],
    }, {
      subtype: 'set_reasoning_effort',
      label: 'Reasoning effort',
      params: [{ key: 'effort', options: [
        { value: 'medium', label: 'Medium', description: 'Balanced' },
        { value: 'high', label: 'High', description: 'Deeper' },
      ] }],
    }],
    builtin_commands: [],
    skill_commands: [],
    current_model: null,
    current_reasoning_effort: null,
    has_active_session: false,
    default_implementer: { model: 'claude-opus-5-5', effort: 'medium' },
    ladder_rungs: [
      { model: 'claude-opus-5-5', effort: 'medium', label: 'Opus 5.5', estimated: true, intelligence: { multiple: 1, label: '1.0×' } },
      { model: 'claude-opus-5-5', effort: 'high', label: 'Opus 5.5', estimated: true, intelligence: { multiple: 1.08, label: '1.08×' } },
    ],
  } as unknown as CodingAgentCommandsResponse,
  codex: {
    control_commands: [{
      subtype: 'set_model',
      label: 'Model',
      params: [{
        key: 'model',
        options: [
          { value: 'default', label: 'Default (recommended)', description: '' },
          { value: 'gpt-6-codex', label: 'GPT-6 Codex', description: '', reasoning_efforts: ['medium', 'high'] },
          { value: 'gpt-6.3-astra', label: 'GPT-6.3 Astra', description: '', reasoning_efforts: ['medium'] },
        ],
      }],
    }, {
      subtype: 'set_reasoning_effort',
      label: 'Reasoning effort',
      params: [{ key: 'effort', options: [
        { value: 'medium', label: 'Medium', description: 'Balanced' },
        { value: 'high', label: 'High', description: 'Deeper' },
      ] }],
    }],
    builtin_commands: [],
    skill_commands: [],
    current_model: null,
    current_reasoning_effort: null,
    has_active_session: false,
    default_implementer: { model: 'gpt-6-codex', effort: 'high' },
    ladder_rungs: [
      { model: 'gpt-6-codex', effort: 'medium', label: 'GPT-6 Codex', estimated: true, intelligence: { multiple: 1, label: '1.0×' } },
      { model: 'gpt-6-codex', effort: 'high', label: 'GPT-6 Codex', estimated: true, intelligence: { multiple: 1.05, label: '1.05×' } },
    ],
  } as unknown as CodingAgentCommandsResponse,
  pi: {
    control_commands: [{
      subtype: 'set_model',
      label: 'Model',
      params: [{
        key: 'model',
        options: [
          { value: 'default', label: 'Default (recommended)', description: '' },
          { value: 'gemini-4-neon', label: 'Gemini 4 Neon', description: '', reasoning_efforts: ['medium', 'high'] },
        ],
      }],
    }, {
      subtype: 'set_reasoning_effort',
      label: 'Reasoning effort',
      params: [{ key: 'effort', options: [
        { value: 'medium', label: 'Medium', description: 'Balanced' },
        { value: 'high', label: 'High', description: 'Deeper' },
      ] }],
    }],
    builtin_commands: [],
    skill_commands: [],
    current_model: null,
    current_reasoning_effort: null,
    has_active_session: false,
    default_implementer: { model: 'gemini-4-neon', effort: 'medium' },
    ladder_rungs: [
      { model: 'gemini-4-neon', effort: 'medium', label: 'Gemini 4 Neon', estimated: true, intelligence: { multiple: 1, label: '1.0×' } },
      { model: 'gemini-4-neon', effort: 'high', label: 'Gemini 4 Neon', estimated: true, intelligence: { multiple: 1.05, label: '1.05×' } },
    ],
  } as unknown as CodingAgentCommandsResponse,
  copilot: {
    control_commands: [{
      subtype: 'set_model',
      label: 'Model',
      params: [{
        key: 'model',
        options: [
          { value: 'default', label: 'Default (recommended)', description: '' },
          { value: 'fusion', label: 'Copilot Fusion', description: '', reasoning_efforts: ['medium', 'high', 'max'] },
        ],
      }],
    }, {
      subtype: 'set_reasoning_effort',
      label: 'Reasoning effort',
      params: [{ key: 'effort', options: [
        { value: 'medium', label: 'medium', description: '' },
        { value: 'high', label: 'high', description: '' },
        { value: 'max', label: 'max', description: '' },
      ] }],
    }],
    builtin_commands: [],
    skill_commands: [],
    current_model: null,
    current_reasoning_effort: null,
    has_active_session: false,
    default_implementer: { model: 'fusion', effort: 'medium' },
    ladder_rungs: [
      { model: 'fusion', effort: 'medium', label: 'Copilot Fusion', estimated: true, intelligence: { multiple: 1, label: '1.0×' } },
      { model: 'fusion', effort: 'high', label: 'Copilot Fusion', estimated: true, intelligence: { multiple: 1.1, label: '1.1×' } },
      { model: 'fusion', effort: 'max', label: 'Copilot Fusion', estimated: true, intelligence: { multiple: 1.2, label: '1.2×' } },
    ],
  } as unknown as CodingAgentCommandsResponse,
};

const { fetchMock } = vi.hoisted(() => ({
  fetchMock: vi.fn((_threadId?: string, _repoId?: string, _agent?: CodingAgent) =>
    Promise.resolve({} as CodingAgentCommandsResponse)),
}));

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  fetchCodingAgentCommands: fetchMock,
}));

const { RungControl } = await import('../RungControl');
const { _resetRungCacheForTesting } = await import('../useRungState');
const { controlMenuParts } = await import('../controlMenuParts');
const { intelligenceLadderVersion } = await import('../../../store/store');
const { LADDER_PREFS } = await import('../../../store/intelligenceLadderPrefs');
const codexLadderVersion = LADDER_PREFS.codex.version;

beforeAll(async () => {
  const { startIdlePrefetch } = await import('../../../utils/idlePrefetch');
  startIdlePrefetch();
  await controlMenuParts.preload();
});

let host: HTMLDivElement;

async function settle(): Promise<void> {
  for (let i = 0; i < 40; i++) await new Promise((r) => setTimeout(r, 0));
}

beforeEach(() => {
  _resetRungCacheForTesting();
  fetchMock.mockReset();
  fetchMock.mockImplementation((_threadId?: string, _repoId?: string, agent?: CodingAgent) =>
    Promise.resolve(responses[agent ?? 'claude-code']));
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 200 })));
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  composeSelections.value = new Map();
  intelligenceLadderVersion.value = 0;
  codexLadderVersion.value = 0;
  vi.unstubAllGlobals();
});

it('follows Codex ladder changes without offering stale rungs during refresh or remount', async () => {
  const codex = responses.codex;
  const astra = { model: 'gpt-6.3-astra', label: 'GPT-6.3 Astra', effort: 'medium' };
  const enabled: CodingAgentCommandsResponse = {
    ...codex,
    ladder_rungs: [
      ...(codex.ladder_rungs ?? []),
      { ...astra, estimated: false, intelligence: null, cost: null, time: null },
    ],
  };
  let response: CodingAgentCommandsResponse | Promise<CodingAgentCommandsResponse> = codex;
  fetchMock.mockImplementation((_threadId, _repoId, agent) =>
    Promise.resolve(agent === 'codex' ? response : responses[agent ?? 'claude-code']));
  async function mountAndOpen() {
    render(<RungControl composeThreadId="d-astra" codingAgent="codex" />, host);
    await settle();
    host.querySelector<HTMLButtonElement>('.rung-trigger')!.click();
    await settle();
  }
  await mountAndOpen();
  const astraOption = () => [...document.querySelectorAll<HTMLElement>('.control-option')]
    .find(el => el.textContent?.includes(astra.label));
  expect(astraOption()).toBeUndefined();

  response = enabled;
  codexLadderVersion.value++;
  await settle();
  expect(astraOption()).toBeDefined();

  response = new Promise(() => {});
  fetchMock.mockClear();
  intelligenceLadderVersion.value++;
  await settle();
  expect(fetchMock).toHaveBeenCalledWith(undefined, '', 'codex');
  expect(astraOption()).toBeDefined();

  codexLadderVersion.value++;
  await settle();
  expect(astraOption()).toBeUndefined();
  render(null, host);
  await mountAndOpen();
  expect(astraOption()).toBeUndefined();
  expect(document.body.textContent).toContain('Edit the intelligence ladder');

  response = enabled;
  codexLadderVersion.value++;
  await settle();
  astraOption()!.click();
  expect(getComposeSelectionOverride('d-astra')).toMatchObject({
    ccModel: astra.model,
    ccReasoningEffort: astra.effort,
  });
});

describe('switching harness in a draft updates the rung', () => {
  it('shows the target agent rung immediately on the first switch without flashing pending', async () => {
    render(<RungControl composeThreadId="d-first" codingAgent="claude-code" />, host);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.5');

    let resolveFresh: ((value: CodingAgentCommandsResponse) => void) | undefined;
    fetchMock.mockImplementationOnce(() => new Promise((r) => { resolveFresh = r; }));

    render(<RungControl composeThreadId="d-first" codingAgent="codex" />, host);

    const pill = host.querySelector('.rung-pill')!;
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('GPT-6 Codex');
    expect(host.querySelector('.rung-trigger')?.textContent).not.toContain('Model and effort');

    await settle();
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('GPT-6 Codex');
    expect(resolveFresh).toBeTypeOf('function');

    resolveFresh!(responses.codex);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('GPT-6 Codex');
  });

  it('holds the previous face instead of flashing Model and effort when switching before prefetch resolves', async () => {
    let resolvePi!: (value: CodingAgentCommandsResponse) => void;
    const piPromise = new Promise<CodingAgentCommandsResponse>((r) => { resolvePi = r; });
    fetchMock.mockImplementation((_threadId?: string, _repoId?: string, agent?: CodingAgent) => {
      if (agent === 'pi') return piPromise;
      return Promise.resolve(responses[agent ?? 'claude-code']);
    });

    render(<RungControl composeThreadId="d-fast-click" codingAgent="claude-code" />, host);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.5');

    const piCallsBeforeSwitch = fetchMock.mock.calls.filter(([, , a]) => a === 'pi').length;
    expect(piCallsBeforeSwitch).toBe(1);

    render(<RungControl composeThreadId="d-fast-click" codingAgent="pi" />, host);

    const pill = host.querySelector('.rung-pill')!;
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).not.toContain('Model and effort');
    expect(host.querySelectorAll('.rung-sizer').length).toBeGreaterThan(0);

    await settle();
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).not.toContain('Model and effort');
    expect(fetchMock.mock.calls.filter(([, , a]) => a === 'pi')).toHaveLength(1);

    resolvePi(responses.pi);
    await settle();
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Gemini 4 Neon');
  });

  it('does not carry one active thread face onto another uncached active thread', async () => {
    let resolveThreadB!: (value: CodingAgentCommandsResponse) => void;
    const threadBPromise = new Promise<CodingAgentCommandsResponse>((r) => { resolveThreadB = r; });
    fetchMock.mockImplementation((threadId?: string) => {
      if (threadId === 't-b') return threadBPromise;
      return Promise.resolve({
        ...responses['claude-code'],
        current_model: 'claude-opus-5-5',
        current_reasoning_effort: 'high',
        has_active_session: true,
      } as unknown as CodingAgentCommandsResponse);
    });

    render(<RungControl threadId="t-a" codingAgent="claude-code" />, host);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.5');

    render(<RungControl threadId="t-b" codingAgent="codex" />, host);

    const pill = host.querySelector('.rung-pill')!;
    expect(pill.hasAttribute('data-pending')).toBe(true);
    expect(host.querySelector('.rung-trigger')?.textContent).not.toContain('Opus 5.5');

    resolveThreadB({
      ...responses.codex,
      current_model: 'gpt-6-codex',
      current_reasoning_effort: 'high',
      has_active_session: true,
    } as unknown as CodingAgentCommandsResponse);
    await settle();
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('GPT-6 Codex');
  });

  it('keeps the rung face without pending flicker when switching compose repo', async () => {
    patchComposeSelection('d-repo', { scope: { kind: 'external', repoId: 'repo-a' } });
    render(<RungControl composeThreadId="d-repo" codingAgent="claude-code" />, host);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.5');

    fetchMock.mockClear();
    patchComposeSelection('d-repo', { scope: { kind: 'external', repoId: 'repo-b' } });
    render(<RungControl composeThreadId="d-repo" codingAgent="claude-code" />, host);

    const pill = host.querySelector('.rung-pill')!;
    expect(pill.hasAttribute('data-pending')).toBe(false);
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.5');

    await settle();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('clears a stale model override from another harness so the active harness shows its own default rung', async () => {
    patchComposeSelection('d1', {
      codingAgent: 'claude-code',
      ccModel: 'gemini-4-neon',
      ccReasoningEffort: 'medium',
    });

    render(<RungControl composeThreadId="d1" codingAgent="claude-code" />, host);
    await settle();

    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.5');
    expect(host.querySelector('.rung-trigger')?.textContent).not.toContain('Gemini');
    expect(getComposeSelectionOverride('d1').ccModel).toBeNull();
    expect(getComposeSelectionOverride('d1').ccReasoningEffort).toBeNull();
  });

  it('switches the shown rung when codingAgent changes from pi to codex', async () => {
    render(<RungControl composeThreadId="d2" codingAgent="pi" />, host);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Gemini 4 Neon');

    render(<RungControl composeThreadId="d2" codingAgent="codex" />, host);
    await settle();
    expect(host.querySelector('.rung-trigger')?.textContent).toContain('GPT-6 Codex');
  });

  it('clears an unsupported reasoning effort on a valid model while preserving the model', async () => {
    patchComposeSelection('d3', {
      codingAgent: 'claude-code',
      ccModel: 'claude-opus-5-5',
      ccReasoningEffort: 'max',
    });

    render(<RungControl composeThreadId="d3" codingAgent="claude-code" />, host);
    await settle();

    expect(getComposeSelectionOverride('d3').ccModel).toBe('claude-opus-5-5');
    expect(getComposeSelectionOverride('d3').ccReasoningEffort).toBeNull();
  });

  it('does not erase a saved draft model from a stale cached catalog before the fresh response resolves', async () => {
    render(<RungControl composeThreadId="d-seed" codingAgent="claude-code" />, host);
    await settle();
    render(null, host);

    let resolveFresh!: (value: CodingAgentCommandsResponse) => void;
    fetchMock.mockImplementationOnce(() => new Promise((r) => { resolveFresh = r; }));

    patchComposeSelection('d4', {
      codingAgent: 'claude-code',
      ccModel: 'claude-sonnet-6',
      ccReasoningEffort: 'high',
    });

    render(<RungControl composeThreadId="d4" codingAgent="claude-code" />, host);
    await settle();

    expect(getComposeSelectionOverride('d4').ccModel).toBe('claude-sonnet-6');
    expect(getComposeSelectionOverride('d4').ccReasoningEffort).toBe('high');

    resolveFresh({
      ...responses['claude-code'],
      control_commands: [{
        subtype: 'set_model',
        label: 'Model',
        params: [{
          key: 'model',
          options: [
            { value: 'default', label: 'Default (recommended)', description: '' },
            { value: 'claude-opus-5-5', label: 'Opus 5.5', description: '', reasoning_efforts: ['medium', 'high'] },
            { value: 'claude-sonnet-6', label: 'Sonnet 6', description: '', reasoning_efforts: ['medium', 'high'] },
          ],
        }],
      }, responses['claude-code'].control_commands[1]],
    });
    await settle();

    expect(getComposeSelectionOverride('d4').ccModel).toBe('claude-sonnet-6');
    expect(getComposeSelectionOverride('d4').ccReasoningEffort).toBe('high');
  });

  it('retries a failed compose prefetch on the next compose mount', async () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    let piAttempts = 0;
    fetchMock.mockImplementation((_threadId?: string, _repoId?: string, agent?: CodingAgent) => {
      if (agent === 'pi') {
        piAttempts += 1;
        if (piAttempts === 1) return Promise.reject(new Error('transient error'));
      }
      return Promise.resolve(responses[agent ?? 'claude-code']);
    });

    try {
      render(<RungControl composeThreadId="d-retry-1" codingAgent="claude-code" />, host);
      await settle();
      expect(piAttempts).toBe(1);

      render(null, host);
      render(<RungControl composeThreadId="d-retry-2" codingAgent="claude-code" />, host);
      await settle();
      expect(piAttempts).toBe(2);

      render(<RungControl composeThreadId="d-retry-2" codingAgent="pi" />, host);
      expect(host.querySelector('.rung-trigger')?.textContent).toContain('Gemini 4 Neon');
    } finally {
      warnSpy.mockRestore();
    }
  });
});
