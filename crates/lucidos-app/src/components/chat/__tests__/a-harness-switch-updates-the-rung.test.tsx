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
          { value: 'claude-opus-5-6', label: 'Opus 5.6', description: '', reasoning_efforts: ['medium', 'high'] },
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
    default_implementer: { model: 'claude-opus-5-6', effort: 'medium' },
    ladder_rungs: [
      { model: 'claude-opus-5-6', effort: 'medium', label: 'Opus 5.6', estimated: true, intelligence: { multiple: 1, label: '1.0×' } },
      { model: 'claude-opus-5-6', effort: 'high', label: 'Opus 5.6', estimated: true, intelligence: { multiple: 1.08, label: '1.08×' } },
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
const { controlMenuParts } = await import('../controlMenuParts');

beforeAll(() => controlMenuParts.preload());

let host: HTMLDivElement;

async function settle(): Promise<void> {
  for (let i = 0; i < 40; i++) await new Promise((r) => setTimeout(r, 0));
}

beforeEach(() => {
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
  vi.unstubAllGlobals();
});

describe('switching harness in a draft updates the rung', () => {
  it('clears a stale model override from another harness so the active harness shows its own default rung', async () => {
    patchComposeSelection('d1', {
      codingAgent: 'claude-code',
      ccModel: 'gemini-4-neon',
      ccReasoningEffort: 'medium',
    });

    render(<RungControl composeThreadId="d1" codingAgent="claude-code" />, host);
    await settle();

    expect(host.querySelector('.rung-trigger')?.textContent).toContain('Opus 5.6');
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
      ccModel: 'claude-opus-5-6',
      ccReasoningEffort: 'max',
    });

    render(<RungControl composeThreadId="d3" codingAgent="claude-code" />, host);
    await settle();

    expect(getComposeSelectionOverride('d3').ccModel).toBe('claude-opus-5-6');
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
            { value: 'claude-opus-5-6', label: 'Opus 5.6', description: '', reasoning_efforts: ['medium', 'high'] },
            { value: 'claude-sonnet-6', label: 'Sonnet 6', description: '', reasoning_efforts: ['medium', 'high'] },
          ],
        }],
      }, responses['claude-code'].control_commands[1]],
    });
    await settle();

    expect(getComposeSelectionOverride('d4').ccModel).toBe('claude-sonnet-6');
    expect(getComposeSelectionOverride('d4').ccReasoningEffort).toBe('high');
  });
});
