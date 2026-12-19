// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest';
import { installSpinnerSync, syncSpinners, SYNCED_ANIMATION_NAME, wallClockStartTime } from './spinnerSync';

const PERIOD_MS = 1000;
const UNSYNCED = 4321;

type FakeAnimation = {
  animationName?: string;
  playState: string;
  startTime: number | null;
  effect: { getComputedTiming: () => { iterations: number; duration: number } };
};

function animation(overrides: Partial<{ animationName: string | undefined; playState: string; iterations: number }> = {}): FakeAnimation {
  const { playState = 'running', iterations = Infinity } = overrides;
  const animationName = 'animationName' in overrides ? overrides.animationName : SYNCED_ANIMATION_NAME;
  return {
    ...(animationName === undefined ? {} : { animationName }),
    playState,
    startTime: UNSYNCED,
    effect: { getComputedTiming: () => ({ iterations, duration: PERIOD_MS }) },
  };
}

function spinnerWith(animations: FakeAnimation[]): HTMLElement {
  const el = document.createElement('span');
  Object.assign(el, { getAnimations: () => animations });
  document.body.append(el);
  return el;
}

function fire(el: Element, type: 'animationstart' | 'animationiteration', animationName = SYNCED_ANIMATION_NAME) {
  const event = new Event(type, { bubbles: true });
  Object.assign(event, { animationName });
  el.dispatchEvent(event);
}

const synced = () => wallClockStartTime(PERIOD_MS, performance.timeOrigin);

describe('wallClockStartTime', () => {
  it('puts frames with different time origins at the same wall-clock phase', () => {
    const phaseAt = (wallMs: number, timeOrigin: number) =>
      (wallMs - timeOrigin - wallClockStartTime(PERIOD_MS, timeOrigin)) % PERIOD_MS;
    const wall = 1_700_000_012_345.5;
    expect(phaseAt(wall, 1_700_000_000_000)).toBeCloseTo(phaseAt(wall, 1_700_000_003_777.25));
  });
});

describe('syncSpinners', () => {
  afterEach(() => { document.body.innerHTML = ''; });

  it('brings a resumed subtree into phase at once, without waiting for an event', () => {
    const spin = animation();
    syncSpinners(spinnerWith([spin]));
    expect(spin.startTime).toBe(synced());
  });

  it('does nothing where the platform has no getAnimations', () => {
    expect(() => syncSpinners(document.createElement('div'))).not.toThrow();
  });
});

describe('installSpinnerSync', () => {
  let uninstall: (() => void) | undefined;
  afterEach(() => { uninstall?.(); document.body.innerHTML = ''; });

  it('anchors a starting infinite spin animation to the wall clock', () => {
    uninstall = installSpinnerSync();
    const spin = animation();
    fire(spinnerWith([spin]), 'animationstart');
    expect(spin.startTime).toBe(synced());
  });

  it('re-syncs a spinner that drifted, at its next iteration', () => {
    uninstall = installSpinnerSync();
    const spin = animation();
    fire(spinnerWith([spin]), 'animationiteration');
    expect(spin.startTime).toBe(synced());
  });

  it('leaves finite, paused, unnamed and differently named animations alone', () => {
    uninstall = installSpinnerSync();
    const others = [
      animation({ iterations: 1 }),
      animation({ playState: 'paused' }),
      animation({ animationName: undefined }),
      animation({ animationName: 'pulse' }),
    ];
    fire(spinnerWith(others), 'animationstart');
    for (const other of others) expect(other.startTime).toBe(UNSYNCED);
  });

  it('ignores events for animations other than spin', () => {
    uninstall = installSpinnerSync();
    const spin = animation();
    fire(spinnerWith([spin]), 'animationstart', 'pulse');
    expect(spin.startTime).toBe(UNSYNCED);
  });

  it('stops syncing once uninstalled', () => {
    installSpinnerSync()();
    const spin = animation();
    fire(spinnerWith([spin]), 'animationstart');
    expect(spin.startTime).toBe(UNSYNCED);
  });
});
