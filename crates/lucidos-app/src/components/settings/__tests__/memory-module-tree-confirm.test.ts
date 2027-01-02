// @vitest-environment jsdom
import { describe, it, expect, beforeAll, beforeEach, afterEach, vi } from 'vitest';
import type { BackgroundModels, TreeBackfillEstimate } from '../../../api/types';

const {
  getTreeBackfillEstimate, getTreeBackfill, getBackgroundModels, setMemoryModule, saveModelSelection,
} = vi.hoisted(() => ({
  getTreeBackfillEstimate: vi.fn<() => Promise<TreeBackfillEstimate>>(),
  getTreeBackfill: vi.fn(),
  getBackgroundModels: vi.fn<() => Promise<BackgroundModels>>(),
  setMemoryModule: vi.fn<(m: string) => Promise<void>>(),
  saveModelSelection: vi.fn<(m: string, r: string, p: unknown) => Promise<void>>(),
}));

vi.mock('../../../api/client', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../../../api/client');
  return { ...actual, getTreeBackfillEstimate, getTreeBackfill, getBackgroundModels };
});

vi.mock('../../../store/actions/preferences', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../../../store/actions/preferences');
  return { ...actual, setMemoryModule, saveModelSelection };
});

import { stubIntentFieldObservers } from '../../triggers/__tests__/intentFieldStubs';

stubIntentFieldObservers();

const ESTIMATE: TreeBackfillEstimate = {
  calls: { low: 210_000, high: 260_000 },
  usable_secs: { low: 20 * 60, high: 80 * 60 },
  complete_secs: { low: 6 * 3600, high: 19 * 3600 },
  daily_calls: { low: 700, high: 900 },
  turn_calls: { low: 7.6, high: 10.9 },
  costs: [{
    model: 'gpt-6.1-sol',
    by_effort: [{
      effort: 'low',
      usable_secs: { low: 30 * 60, high: 30 * 60 },
      complete_secs: { low: 2 * 3600, high: 3 * 3600 },
      backfill_usd: { low: 1100, high: 2300 },
      backfill_usd_central: 1700,
      daily_usd: { low: 12, high: 30 },
      daily_usd_central: 20,
      turn_usd: { low: 0.04, high: 0.09 },
      turn_usd_central: 0.06,
      cap_usd: 2550,
    }, {
      effort: 'medium',
      usable_secs: { low: 30 * 60, high: 60 * 60 },
      complete_secs: { low: 2 * 3600, high: 5 * 3600 },
      backfill_usd: { low: 1200, high: 3100 },
      backfill_usd_central: 2000,
      daily_usd: { low: 13, high: 38 },
      daily_usd_central: 24,
      turn_usd: { low: 0.05, high: 0.11 },
      turn_usd_central: 0.07,
      cap_usd: 3000,
    }],
  }],
};

vi.setConfig({ testTimeout: 30_000 });

beforeAll(async () => {
  await import('../MemoryModuleSection');
}, 30_000);

async function mount(
  host: HTMLElement,
  data: Record<string, string> = { memory_module: 'classic' },
): Promise<() => void> {
  const { h, render } = await import('preact');
  const store = await import('../../../store/store');
  const { MemoryModuleSection } = await import('../MemoryModuleSection');
  store.preferences.value = { status: 'loaded', data };
  render(h(MemoryModuleSection, {}), host);
  return () => render(null, host);
}

function button(host: HTMLElement, name: string): HTMLButtonElement {
  const found = [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === name);
  if (!found) throw new Error(`no "${name}" button`);
  return found;
}

function eventually(check: () => void): Promise<void> {
  return vi.waitFor(check, { timeout: 10_000, interval: 10 });
}

function confirmDialog(host: HTMLElement): Element | null {
  return host.querySelector('[data-role="tree-confirm"]');
}

function estimateText(host: HTMLElement): string {
  return host.querySelector('[data-role="tree-estimate"]')?.textContent ?? '';
}

describe('choosing Tree', () => {
  let host: HTMLElement;
  let unmount: () => void = () => {};

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    getTreeBackfillEstimate.mockReset();
    getTreeBackfill.mockReset().mockResolvedValue({ state: 'off', started: false });
    getBackgroundModels.mockReset().mockResolvedValue({
      model_summary_compaction: {
        model: 'gpt-6.1-sol',
        effort: 'low',
        source: 'default',
        reachable: true,
        generation: null,
        not_served: [],
        needs_vision: false,
        asks_no_model: false,
        unresolved: null,
        vision: true,
        recommended: [
          { model: 'gpt-6.1-sol', effort: 'low' },
          { model: 'gemini-3.8-flash', effort: 'low' },
          { model: 'claude-fable-5-1', effort: 'low' },
        ],
      },
    });
    setMemoryModule.mockReset().mockResolvedValue(undefined);
    saveModelSelection.mockReset().mockResolvedValue(undefined);
  });

  afterEach(() => {
    unmount();
    host.remove();
  });

  it('opens the estimate, and writes nothing until Start', async () => {
    let resolve: (e: TreeBackfillEstimate) => void = () => {};
    getTreeBackfillEstimate.mockReturnValue(new Promise((r) => { resolve = r; }));
    unmount = await mount(host);

    button(host, 'Tree').click();
    await eventually(() => expect(confirmDialog(host)).not.toBeNull());
    expect(setMemoryModule).not.toHaveBeenCalled();
    expect(button(host, 'Start Tree').disabled).toBe(true);

    resolve(ESTIMATE);
    await eventually(() => {
      const estimate = estimateText(host);
      expect(estimate).toContain('210K to 260K');
      expect(estimate).toContain('$1,100 to $2,300');
      expect(estimate).toContain('Pauses at$2,550');
      expect(estimate).toContain('Usable in30 minutes');
      expect(estimate).toContain('Complete in2 to 3 hours');
      expect(button(host, 'Start Tree').disabled).toBe(false);
    });
    expect(setMemoryModule).not.toHaveBeenCalled();

    button(host, 'Start Tree').click();
    await eventually(() => expect(setMemoryModule).toHaveBeenCalledExactlyOnceWith('tree'));
  });

  it('opens as a modal dialog, and its X writes nothing', async () => {
    getTreeBackfillEstimate.mockResolvedValue(ESTIMATE);
    unmount = await mount(host);
    expect(button(host, 'Tree').getAttribute('aria-haspopup')).toBe('dialog');

    button(host, 'Tree').click();
    const modelPicker = () => confirmDialog(host)
      ?.querySelector<HTMLButtonElement>('.model-selection-field .dropdown-trigger');
    await eventually(() => expect(modelPicker()).toBeTruthy());
    const dialog = confirmDialog(host)!;
    expect(dialog.getAttribute('role')).toBe('dialog');
    expect(dialog.getAttribute('aria-modal')).toBe('true');
    expect(dialog.closest('.modal-overlay')).not.toBeNull();

    modelPicker()!.click();
    await eventually(() => expect(dialog.querySelector('.dropdown-menu')).not.toBeNull());
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await eventually(() => expect(dialog.querySelector('.dropdown-menu')).toBeNull());
    expect(confirmDialog(host)).not.toBeNull();

    host.querySelector<HTMLButtonElement>('[data-role="surface-close"]')!.click();
    await eventually(() => expect(confirmDialog(host)).toBeNull());
    expect(setMemoryModule).not.toHaveBeenCalled();
  });

  it('writes nothing on Cancel', async () => {
    getTreeBackfillEstimate.mockResolvedValue(ESTIMATE);
    unmount = await mount(host);

    button(host, 'Tree').click();
    await eventually(() => expect(confirmDialog(host)).not.toBeNull());
    button(host, 'Cancel').click();
    await eventually(() => expect(confirmDialog(host)).toBeNull());
    expect(setMemoryModule).not.toHaveBeenCalled();
  });

  it('writes Classic on a workspace that never chose', async () => {
    unmount = await mount(host, {});
    expect(button(host, 'Classic').getAttribute('aria-pressed')).toBe('true');

    button(host, 'Classic').click();
    expect(setMemoryModule).toHaveBeenCalledExactlyOnceWith('classic');
  });

  it('shows only the error when the estimate fails, and Try again reads it again', async () => {
    getTreeBackfillEstimate
      .mockRejectedValueOnce(new Error('Request timed out after 60000ms'))
      .mockResolvedValueOnce(ESTIMATE);
    unmount = await mount(host);

    button(host, 'Tree').click();
    await eventually(() => expect(host.textContent)
      .toContain('Could not estimate the cost: Request timed out after 60000ms'));
    expect(host.querySelector('[data-role="tree-estimate"]')).toBeNull();
    expect(button(host, 'Start Tree').disabled).toBe(true);

    button(host, 'Try again').click();
    await eventually(() => {
      expect(estimateText(host)).toContain('210K to 260K');
      expect(host.textContent).not.toContain('Could not estimate the cost');
      expect(button(host, 'Start Tree').disabled).toBe(false);
    });
    expect(getTreeBackfillEstimate).toHaveBeenCalledTimes(2);
  });

  it('says a model it cannot price has no estimate', async () => {
    getTreeBackfillEstimate.mockResolvedValue({ ...ESTIMATE, costs: [] });
    unmount = await mount(host);

    button(host, 'Tree').click();
    await eventually(() => {
      const estimate = estimateText(host);
      expect(estimate).toContain('No estimate for this model');
      expect(estimate).toContain('No cap for this model');
      expect(estimate).toContain('Complete in6 to 19 hours');
    });
  });

  it('says when it cannot read the compactor model, and still allows Start', async () => {
    getTreeBackfillEstimate.mockResolvedValue(ESTIMATE);
    getBackgroundModels.mockRejectedValue(new Error('engine unreachable'));
    unmount = await mount(host);

    button(host, 'Tree').click();
    await eventually(() => {
      expect(confirmDialog(host)?.textContent).toContain('Could not read the default model');
      expect(estimateText(host)).toContain('210K to 260K');
      expect(button(host, 'Start Tree').disabled).toBe(false);
    });
    expect(estimateText(host)).not.toContain('No estimate for this model');
  });

  it('prices a stored model over the resolved default', async () => {
    getTreeBackfillEstimate.mockResolvedValue({
      ...ESTIMATE,
      costs: [
        ...ESTIMATE.costs,
        {
          model: 'claude-fable-5-1',
          by_effort: [{
            effort: 'low',
            usable_secs: ESTIMATE.usable_secs,
            complete_secs: ESTIMATE.complete_secs,
            backfill_usd: { low: 2200, high: 4600 },
            backfill_usd_central: 3400,
            daily_usd: { low: 24, high: 60 },
            daily_usd_central: 40,
            turn_usd: { low: 0.08, high: 0.18 },
            turn_usd_central: 0.12,
            cap_usd: 5100,
          }],
        },
      ],
    });
    unmount = await mount(host, { memory_module: 'classic', model_summary_compaction: 'claude-fable-5-1' });

    button(host, 'Tree').click();
    await eventually(() => expect(estimateText(host)).toContain('$2,200 to $4,600'));
  });

  it('prices and times the stored tier, not the model', async () => {
    getTreeBackfillEstimate.mockResolvedValue(ESTIMATE);
    unmount = await mount(host, { memory_module: 'classic', reasoning_summary_compaction: 'medium' });

    button(host, 'Tree').click();
    await eventually(() => {
      expect(estimateText(host)).toContain('$1,200 to $3,100');
      expect(estimateText(host)).toContain('Complete in2 to 5 hours');
    });
  });

  it('offers the recommended tier only while another is picked', async () => {
    getTreeBackfillEstimate.mockResolvedValue(ESTIMATE);
    const store = await import('../../../store/store');
    unmount = await mount(host);

    button(host, 'Tree').click();
    await eventually(() => expect(estimateText(host)).toContain('$1,100 to $2,300'));
    expect(host.querySelector('[data-role="tree-recommended-tier"]')).toBeNull();

    store.preferences.value = {
      status: 'loaded',
      data: { memory_module: 'classic', reasoning_summary_compaction: 'medium' },
    };
    await eventually(() => expect(host.querySelector('[data-role="tree-recommended-tier"]')?.textContent)
      .toContain('Low is recommended for'));
    button(host, 'Use Low').click();
    expect(saveModelSelection).toHaveBeenCalledExactlyOnceWith(
      'model_summary_compaction',
      'reasoning_summary_compaction',
      { model: 'gpt-6.1-sol', reasoningEffort: 'low' },
    );
  });

  it('goes straight back to Tree once a backfill has started', async () => {
    getTreeBackfill.mockResolvedValue({ state: 'off', started: true });
    const { treeBackfillStarted } = await import('../../../store/actions/treeBackfill');
    unmount = await mount(host);
    await eventually(() => expect(treeBackfillStarted()).toBe(true));

    button(host, 'Tree').click();
    await eventually(() => expect(setMemoryModule).toHaveBeenCalledExactlyOnceWith('tree'));
    expect(confirmDialog(host)).toBeNull();
    expect(getTreeBackfillEstimate).not.toHaveBeenCalled();
  });

  it('names the compactor model rather than asking for one', async () => {
    unmount = await mount(host, { memory_module: 'tree' });
    const note = () => host.querySelector('[data-role="memory-compaction-link"]')?.textContent;
    await eventually(() => expect(note()).toContain("GPT-6.1 Sol writes Tree's summaries. Change it under"));
    expect(note()).not.toContain('Pick it');
  });
});
