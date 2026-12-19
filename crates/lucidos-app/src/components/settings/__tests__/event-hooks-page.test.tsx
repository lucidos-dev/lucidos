// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { EventHook, EventHookArmMode } from '../../../api/client';

const api = vi.hoisted(() => ({
  resolve: (_: EventHook[]) => {},
  arm: vi.fn((_: EventHook, _mode?: EventHookArmMode) => Promise.resolve()),
  disarm: vi.fn((_: EventHook) => Promise.resolve()),
  remove: vi.fn((_: EventHook) => Promise.resolve()),
}));

vi.mock('../../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../api/client')>()),
  fetchEventHooks: () => new Promise<EventHook[]>((r) => { api.resolve = r; }),
  armEventHook: api.arm,
  disarmEventHook: api.disarm,
  removeEventHook: api.remove,
}));

import {
  EventHooksPage,
  hookState,
  hookVerbs,
  observationsSummaryLine,
  staleArmingLine,
} from '../EventHooksPage';
import { SPINNER_DELAY_MS } from '../../../hooks/useDelayedLoading';
import { confirmState } from '../../../store/store';

const DEFINITION = { name: 'Deploy guard', event_type: 'ChangeApplied', script: 'check.sh' };
const ARMING = {
  slug: 'deploy-guard',
  event_type: 'ChangeApplied',
  content_hash: 'abc',
  mode: 'enforcing' as const,
  armed_at: '2026-11-19T09:00:00Z',
};
const OBSERVING_ARMING = {
  ...ARMING,
  mode: 'observing' as const,
};

function valid(over: Partial<EventHook> = {}): EventHook {
  return {
    status: 'valid',
    slug: 'deploy-guard',
    event_kind: 'system',
    definition: DEFINITION,
    arm_state: 'disarmed',
    armed: null,
    content_hash: 'abc',
    arm_refusal: null,
    remove_refusal: null,
    ...over,
  } as EventHook;
}

function missing(over: Partial<EventHook> = {}): EventHook {
  return {
    status: 'missing',
    slug: 'deploy-guard',
    arm_state: 'changed',
    armed: ARMING,
    arm_refusal: 'Its folder is gone from data/hooks/.',
    remove_refusal: null,
    ...over,
  } as EventHook;
}

describe('a row names its state and its verbs', () => {
  it('offers Observe and Arm to a disarmed hook, and step-down or disarm once armed', () => {
    expect(hookState(valid())).toBe('Disarmed');
    expect(hookVerbs(valid())).toEqual({ observe: true, arm: true, disarm: false });
    const observing = valid({ arm_state: 'observing', armed: OBSERVING_ARMING });
    expect(hookState(observing)).toBe('Observing');
    expect(hookVerbs(observing)).toEqual({ observe: false, arm: true, disarm: true });
    expect(staleArmingLine(observing)).toBeNull();
    const armed = valid({ arm_state: 'armed', armed: ARMING });
    expect(hookState(armed)).toBe('Armed');
    expect(hookVerbs(armed)).toEqual({ observe: true, arm: false, disarm: true });
    expect(staleArmingLine(armed)).toBeNull();
  });

  it('distinguishes changed copy between enforcing and observing hooks', () => {
    const changedArmed = valid({ arm_state: 'changed', armed: ARMING, content_hash: 'def' });
    expect(hookState(changedArmed)).toBe('Changed');
    expect(hookVerbs(changedArmed)).toEqual({ observe: true, arm: true, disarm: true });
    expect(staleArmingLine(changedArmed)).toContain('refuses its events');

    const changedObserving = valid({ arm_state: 'changed', armed: OBSERVING_ARMING, content_hash: 'def' });
    expect(staleArmingLine(changedObserving)).toContain('stopped running it without blocking work');
  });

  it('formats 7-day observations only for observing rows', () => {
    expect(observationsSummaryLine(valid())).toBeNull();
    expect(observationsSummaryLine(valid({ arm_state: 'observing', armed: OBSERVING_ARMING })))
      .toBe('7d: No observations yet');
    expect(observationsSummaryLine(valid({
      arm_state: 'observing',
      armed: OBSERVING_ARMING,
      observations_7d: {
        total: 45,
        allowed: 42,
        refused: 3,
        needs_input: 0,
        timed_out: 0,
        crashed: 0,
        invalid_answer: 0,
        changed: 0,
        unavailable: 0,
      },
    }))).toBe('7d: 42 allowed · 3 refused · 0 timeouts');
  });

  it('calls a gone folder Missing, which cannot be armed again', () => {
    expect(hookState(missing())).toBe('Missing');
    expect(hookVerbs(missing())).toEqual({ observe: false, arm: false, disarm: true });
    expect(staleArmingLine(missing())).toContain('folder is gone');
    expect(staleArmingLine(missing({ armed: OBSERVING_ARMING }))).toContain('without blocking work');
  });
});

describe('the page', () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    api.arm.mockClear();
    api.disarm.mockClear();
    api.remove.mockClear();
    confirmState.value = { visible: false, message: '', okLabel: '' };
    host = document.createElement('div');
    document.body.appendChild(host);
    act(() => { render(<EventHooksPage />, host); });
  });

  afterEach(() => {
    render(null, host);
    host.remove();
    vi.useRealTimers();
  });

  async function land(rows: EventHook[]) {
    await act(async () => { api.resolve(rows); });
  }

  function button(label: string): HTMLButtonElement | undefined {
    return [...host.querySelectorAll<HTMLButtonElement>('.loading-fade-content button')]
      .find((b) => b.textContent === label);
  }

  function removeButton(name = 'Deploy guard'): HTMLButtonElement | undefined {
    return host.querySelector<HTMLButtonElement>(`.loading-fade-content button[aria-label="Remove ${name}"]`) ?? undefined;
  }

  it('draws hook rows as the skeleton once the delay gate opens', () => {
    expect(host.querySelector('.sk-bar')).toBeNull();
    act(() => { vi.advanceTimersByTime(SPINNER_DELAY_MS); });
    expect(host.querySelector('.loading-fade-skeleton .list-row .title .sk-bar')).not.toBeNull();
    expect(host.textContent).not.toContain('Loading');
  });

  it('says so when there are no hooks', async () => {
    await land([]);
    expect(host.querySelector('.empty-state')?.textContent).toBe('No event hooks yet.');
  });

  it('disables Observe and Arm beside the reason it cannot be armed', async () => {
    const why = 'Lucidos does not ask hooks about ChangeApplied events yet, so this hook could never run.';
    await land([valid({ arm_refusal: why })]);
    expect(button('Observe')?.disabled).toBe(true);
    expect(button('Arm')?.disabled).toBe(true);
    expect(host.textContent).toContain(why);
  });

  it('lists an invalid hook by its folder, with its problems', async () => {
    await land([{
      status: 'invalid',
      slug: 'My Hook',
      definition: null,
      problems: ['hook.toml is missing.'],
      arm_state: 'disarmed',
      armed: null,
      arm_refusal: 'Fix the problems listed first.',
      remove_refusal: null,
    }]);
    expect(host.querySelector('.loading-fade-content .title')?.textContent).toBe('My Hook');
    expect(host.querySelector('.error-text')?.textContent).toBe('hook.toml is missing.');
    expect(removeButton('My Hook')).toBeDefined();
  });

  it('observes only after the owner confirms and passes mode observing', async () => {
    await land([valid()]);
    expect(button('Off')?.getAttribute('aria-pressed')).toBe('true');
    act(() => { button('Observe')?.click(); });
    expect(confirmState.value.message).toContain('Observe the event hook "Deploy guard"?');
    expect(confirmState.value.variant).toBe('default');
    expect(api.arm).not.toHaveBeenCalled();
    await act(async () => { confirmState.value.resolve?.(true); });
    expect(api.arm).toHaveBeenCalledWith(
      expect.objectContaining({ slug: 'deploy-guard', content_hash: 'abc' }),
      'observing',
    );
  });

  it('shows 7-day summary on observing rows and promotes to enforcing on Arm', async () => {
    await land([valid({
      arm_state: 'observing',
      armed: OBSERVING_ARMING,
      observations_7d: {
        total: 10,
        allowed: 8,
        refused: 2,
        needs_input: 0,
        timed_out: 0,
        crashed: 0,
        invalid_answer: 0,
        changed: 0,
        unavailable: 0,
      },
    })]);
    expect(button('Observe')?.getAttribute('aria-pressed')).toBe('true');
    expect(host.textContent).toContain('7d: 8 allowed · 2 refused · 0 timeouts');
    act(() => { button('Arm')?.click(); });
    expect(confirmState.value.message).toContain('Arm the event hook "Deploy guard"?');
    await act(async () => { confirmState.value.resolve?.(true); });
    expect(api.arm).toHaveBeenCalledWith(
      expect.objectContaining({ slug: 'deploy-guard', content_hash: 'abc' }),
      'enforcing',
    );
  });

  it('allows stepping down from Armed to Observe', async () => {
    await land([valid({
      arm_state: 'armed',
      armed: ARMING,
      arm_refusal: 'It is armed already.',
    })]);
    expect(button('Arm')?.getAttribute('aria-pressed')).toBe('true');
    expect(button('Observe')?.disabled).toBe(false);
    act(() => { button('Observe')?.click(); });
    expect(confirmState.value.message).toContain('stop blocking ChangeApplied events');
    await act(async () => { confirmState.value.resolve?.(true); });
    expect(api.arm).toHaveBeenCalledWith(
      expect.objectContaining({ slug: 'deploy-guard' }),
      'observing',
    );
  });

  it('disarms immediately on Off without confirmation', async () => {
    await land([valid({
      arm_state: 'armed',
      armed: ARMING,
      arm_refusal: 'It is armed already.',
    })]);
    await act(async () => { button('Off')?.click(); });
    expect(confirmState.value.visible).toBe(false);
    expect(api.disarm).toHaveBeenCalledWith(expect.objectContaining({ slug: 'deploy-guard' }));
  });

  it('clears the active segment and shows Changed when an observing hook is edited', async () => {
    await land([valid({ arm_state: 'changed', armed: OBSERVING_ARMING, content_hash: 'def' })]);
    expect(button('Off')?.getAttribute('aria-pressed')).toBe('false');
    expect(button('Observe')?.getAttribute('aria-pressed')).toBe('false');
    expect(button('Arm')?.getAttribute('aria-pressed')).toBe('false');
    expect(host.textContent).toContain('Changed');
    expect(host.textContent).toContain('stopped running it without blocking work');
  });

  it('omits the trash button on plugin-owned hooks', async () => {
    await land([valid({ plugin_id: 'acme-guards' })]);
    expect(removeButton()).toBeUndefined();
    expect(host.textContent).toContain('From acme-guards');
  });

  it('disables Remove beside the reason it cannot be removed here', async () => {
    const why = "'a`b' does not name a folder under data/hooks/. Rename or delete it outside Lucidos.";
    await land([valid({ remove_refusal: why })]);
    expect(removeButton()?.disabled).toBe(true);
    expect(host.textContent).toContain(why);
  });

  it('asks a danger confirm before it deletes a folder', async () => {
    await land([valid()]);
    act(() => { removeButton()?.click(); });
    expect(confirmState.value.message).toContain('data/hooks/deploy-guard/');
    expect(confirmState.value.variant).toBe('danger');
    await act(async () => { confirmState.value.resolve?.(false); });
    expect(api.remove).not.toHaveBeenCalled();
  });

  it('removes a missing hook with a plain confirm, since no folder is lost', async () => {
    await land([missing()]);
    expect(button('Observe')?.disabled).toBe(true);
    expect(button('Arm')?.disabled).toBe(true);
    act(() => { removeButton('deploy-guard')?.click(); });
    expect(confirmState.value.variant).toBe('default');
    await act(async () => { confirmState.value.resolve?.(true); });
    expect(api.remove).toHaveBeenCalledWith(expect.objectContaining({ slug: 'deploy-guard' }));
  });

  it('enables Observe while disabling Arm for observation-only hooks', async () => {
    const why = 'ChangeProposalChecked is observation-only and can only be armed in observing mode.';
    await land([valid({
      arm_refusal: why,
      observe_refusal: null,
    })]);
    expect(button('Observe')?.disabled).toBe(false);
    expect(button('Arm')?.disabled).toBe(true);
    expect(host.textContent).toContain(why);
  });
});
