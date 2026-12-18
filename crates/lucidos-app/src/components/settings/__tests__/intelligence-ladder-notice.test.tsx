// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { CodingAgentLadderSurface, IntelligenceLadder, LadderSurface, ServedIntelligenceRung } from '../../../api/types';
import { CHAT_LADDER_PREF } from '../../../store/intelligenceLadderPrefs';

const ladder = (surface: LadderSurface, flags: { customised: boolean; climbs: boolean }): IntelligenceLadder => ({
  surface,
  source: 'test',
  estimated: '2026-10-16',
  ...flags,
  shipped_rungs: [],
  default_rung: null,
  reference: null,
  long_prompt_share: null,
  rungs: [],
});

const { getChatLadder, getCodingAgentLadder, setPreference, sortLadder } = vi.hoisted(() => ({
  getChatLadder: vi.fn(),
  getCodingAgentLadder: vi.fn(),
  setPreference: vi.fn(async (_key: string, _value: string) => ({ success: true })),
  sortLadder: vi.fn(async (_surface: LadderSurface) => ({ rungs: [] })),
}));
getCodingAgentLadder.mockImplementation(async (agent: CodingAgentLadderSurface) =>
  ladder(agent, agent === 'claude-code' ? { customised: true, climbs: false } : { customised: false, climbs: true }));

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  getChatLadder,
  getCodingAgentLadder,
  setPreference,
  getModelPrices: async () => ({ checked: '2026-10-16' }),
  sortLadder,
}));

import { IntelligencePage } from '../IntelligencePage';

let host: HTMLDivElement;

async function mount() {
  host = document.createElement('div');
  document.body.appendChild(host);
  await act(async () => { render(<IntelligencePage />, host); });
  await act(async () => { await Promise.resolve(); });
}

beforeEach(() => {
  getChatLadder.mockResolvedValue(ladder('chat', { customised: false, climbs: true }));
  setPreference.mockClear();
  sortLadder.mockClear();
});

afterEach(() => {
  render(null, host);
  host.remove();
});

const section = (name: string) =>
  [...host.querySelectorAll('.ladder-section')].find((s) => s.querySelector('.ladder-title')?.textContent?.includes(name))!;

it('shows the notice and the mark only on the ladder that earns each', async () => {
  await mount();
  const claude = section('Claude Code');
  expect(claude.querySelector('.ladder-notice')?.textContent).toContain('a more intelligent rung sits above a less intelligent one');
  expect(claude.querySelector('.ladder-customised')?.textContent).toBe('Customised');
  for (const other of ['Lucidos Agent', 'Codex']) {
    expect(section(other).querySelector('.ladder-notice')).toBeNull();
    expect(section(other).querySelector('.ladder-customised')).toBeNull();
  }
});

it('asks the engine to sort that ladder when Sort by intelligence is tapped', async () => {
  await mount();
  const button = section('Claude Code').querySelector('.ladder-notice button') as HTMLButtonElement;
  expect(button.textContent).toBe('Sort by intelligence');
  await act(async () => { button.click(); });
  expect(sortLadder).toHaveBeenCalledExactlyOnceWith('claude-code');
});

it('shows the Pi ladder with the name from the coding-agent catalog', async () => {
  await mount();
  expect(getCodingAgentLadder).toHaveBeenCalledWith('pi');
  expect(section('Pi')).toBeDefined();
});

const sample = (model: string, label: string, effort: string, on: boolean): ServedIntelligenceRung => ({
  model, label, effort, on, estimated: on, is_default: false,
  intelligence: null, cost: null, time: null,
});

it('filters and groups off efforts without dropping enabled rungs from the saved list', async () => {
  const rows = [
    sample('gpt-6.2-sol', 'GPT-6.2 Sol', 'medium', true),
    sample('gpt-6.3-astra', 'GPT-6.3 Astra', 'medium', false),
    sample('example-luna', 'Example Luna', 'low', true),
    sample('gpt-6.3-astra', 'GPT-6.3 Astra', 'xhigh', false),
  ];
  getChatLadder.mockResolvedValue({ ...ladder('chat', { customised: false, climbs: true }), rungs: rows });
  await mount();
  const chat = section('Lucidos Agent');
  const search = chat.querySelector<HTMLInputElement>('input[aria-label="Find a model or effort"]');
  expect(search).not.toBeNull();
  await act(async () => {
    search!.value = '6.3 astra';
    search!.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(chat.textContent).toContain('No matching rungs');
  const off = [...chat.querySelectorAll('button')].find(button => button.textContent === 'Off (2)');
  expect(off).toBeDefined();
  await act(async () => { off!.click(); });
  const group = chat.querySelector('[role="group"][aria-label="GPT-6.3 Astra"]')!;
  expect(group.textContent?.match(/Not estimated/g)).toHaveLength(1);
  expect(group.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
  expect(setPreference).not.toHaveBeenCalled();
  await act(async () => {
    group.querySelector<HTMLInputElement>('input[aria-label="GPT-6.3 Astra at xhigh on the ladder"]')!.click();
  });
  expect(setPreference).toHaveBeenCalledExactlyOnceWith(CHAT_LADDER_PREF, 'gpt-6.2-sol=medium, example-luna=low, gpt-6.3-astra=xhigh');
  expect(chat.textContent).toContain('On (1)');
  expect(group.querySelectorAll('input[type="checkbox"]')).toHaveLength(1);
});

it('groups saved model variants and keeps included cost separate from estimates', async () => {
  const model = 'example-opus-5-5';
  const free = sample('x-preview-f-free', 'Ox Alpha', 'low', false);
  getChatLadder.mockResolvedValue({ ...ladder('chat', { customised: true, climbs: true }), rungs: [
    { ...sample(`${model}[1m]`, 'Opus 5.5 (1M)', 'medium', true), model_group: model },
    sample(model, 'Opus 5.5', 'high', false),
    { ...free, cost: { label: 'included', multiple: 0 } },
  ] });
  await mount();
  const chat = section('Lucidos Agent');
  const all = [...chat.querySelectorAll('button')].find(button => button.textContent === 'All (3)')!;
  await act(async () => { all.click(); });
  const opus = chat.querySelector('[role="group"][aria-label="Opus 5.5"]')!;
  expect(opus.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
  expect(opus.textContent).toContain('Opus 5.5 (1M)');
  const ox = chat.querySelector('[role="group"][aria-label="Ox Alpha"]')!;
  expect(ox.textContent?.match(/Not estimated/g)).toHaveLength(1);
  expect(ox.textContent).toContain('included');
});
