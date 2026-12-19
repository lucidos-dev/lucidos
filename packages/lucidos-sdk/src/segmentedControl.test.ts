// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { installSegmentedControls } from './segmentedControl';

interface Box {
  left: number;
  top: number;
  width: number;
  height: number;
}

function setBox(el: HTMLElement, box: Box, offset?: { width: number; height: number }): void {
  el.getBoundingClientRect = () => ({
    x: box.left,
    y: box.top,
    left: box.left,
    top: box.top,
    right: box.left + box.width,
    bottom: box.top + box.height,
    width: box.width,
    height: box.height,
    toJSON: () => ({}),
  });
  Object.defineProperty(el, 'offsetWidth', { configurable: true, value: offset?.width ?? box.width });
  Object.defineProperty(el, 'offsetHeight', { configurable: true, value: offset?.height ?? box.height });
}

class FakeResizeObserver {
  static instances: FakeResizeObserver[] = [];
  observed = new Set<Element>();
  constructor(private cb: ResizeObserverCallback) {
    FakeResizeObserver.instances.push(this);
  }
  observe(target: Element): void { this.observed.add(target); }
  unobserve(target: Element): void { this.observed.delete(target); }
  disconnect(): void { this.observed.clear(); }
  trigger(target: Element): void {
    if (!this.observed.has(target)) return;
    this.cb([{ target } as ResizeObserverEntry], this as unknown as ResizeObserver);
  }
}

const flushMutations = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

describe('installSegmentedControls', () => {
  let cleanup: (() => void) | null = null;
  let origResizeObserver: typeof ResizeObserver | undefined;

  beforeEach(() => {
    document.body.innerHTML = '';
    document.documentElement.removeAttribute('data-motion');
    FakeResizeObserver.instances = [];
    origResizeObserver = globalThis.ResizeObserver;
    globalThis.ResizeObserver = FakeResizeObserver as unknown as typeof ResizeObserver;
  });

  afterEach(() => {
    cleanup?.();
    cleanup = null;
    if (origResizeObserver) {
      globalThis.ResizeObserver = origResizeObserver;
    } else {
      delete (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
    }
  });

  function makeControl(labels: string[], activeIndex: number | null) {
    const control = document.createElement('div');
    control.className = 'segmented-control';
    setBox(control, { left: 100, top: 20, width: 220, height: 34 });
    const buttons = labels.map((label, i) => {
      const btn = document.createElement('button');
      btn.className = `segmented-btn${i === activeIndex ? ' active' : ''}`;
      btn.textContent = label;
      setBox(btn, { left: 103 + i * 70, top: 23, width: 64 + i * 4, height: 28 });
      control.appendChild(btn);
      return btn;
    });
    document.body.appendChild(control);
    return { control, buttons };
  }

  it('snaps the pill to the initial active segment without animating', () => {
    const { control } = makeControl(['Brand', 'Theme', 'Muted'], 1);
    cleanup = installSegmentedControls();

    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('73px');
    expect(control.style.getPropertyValue('--segmented-pill-y')).toBe('3px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('68px');
    expect(control.style.getPropertyValue('--segmented-pill-h')).toBe('28px');
  });

  it('animates smoothly when the active segment changes', async () => {
    const { control, buttons } = makeControl(['Brand', 'Theme', 'Muted'], 0);
    cleanup = installSegmentedControls();

    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('3px');

    buttons[0].classList.remove('active');
    buttons[2].classList.add('active');
    await flushMutations();

    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.getAttribute('data-segmented-animated')).toBe('true');
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('143px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('72px');
  });

  it('skips animation when reduced motion is active', async () => {
    document.documentElement.setAttribute('data-motion', 'reduce');
    const { control, buttons } = makeControl(['Brand', 'Theme', 'Muted'], 0);
    cleanup = installSegmentedControls();

    buttons[0].classList.remove('active');
    buttons[1].classList.add('active');
    await flushMutations();

    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('73px');
  });

  it('preserves an in-flight slide when ResizeObserver fires with unchanged pill geometry', async () => {
    const { control, buttons } = makeControl(['Brand', 'Theme', 'Muted'], 0);
    cleanup = installSegmentedControls();

    buttons[0].classList.remove('active');
    buttons[1].classList.add('active');
    await flushMutations();
    expect(control.getAttribute('data-segmented-animated')).toBe('true');

    FakeResizeObserver.instances[0].trigger(control);
    expect(control.getAttribute('data-segmented-animated')).toBe('true');

    setBox(buttons[1], { left: 185, top: 23, width: 80, height: 28 });
    FakeResizeObserver.instances[0].trigger(control);
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('85px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('80px');
  });

  it('snaps when the first active segment arrives later, then animates subsequent changes', async () => {
    const { control, buttons } = makeControl(['Off', 'On'], null);
    cleanup = installSegmentedControls();

    expect(control.hasAttribute('data-segmented-ready')).toBe(false);

    buttons[0].classList.add('active');
    await flushMutations();
    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);

    buttons[0].classList.remove('active');
    buttons[1].classList.add('active');
    await flushMutations();
    expect(control.getAttribute('data-segmented-animated')).toBe('true');
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('73px');
  });

  it('tracks wrapped direct children and aria-pressed buttons', async () => {
    const control = document.createElement('div');
    control.className = 'segmented-control';
    setBox(control, { left: 50, top: 10, width: 200, height: 34 });

    const segA = document.createElement('div');
    segA.className = 'update-channel-segment active';
    setBox(segA, { left: 53, top: 13, width: 90, height: 28 });
    const btnA = document.createElement('button');
    btnA.className = 'segmented-btn active';
    setBox(btnA, { left: 53, top: 13, width: 65, height: 28 });
    segA.appendChild(btnA);

    const segB = document.createElement('div');
    segB.className = 'update-channel-segment';
    setBox(segB, { left: 145, top: 13, width: 85, height: 28 });

    control.append(segA, segB);
    document.body.appendChild(control);

    cleanup = installSegmentedControls();
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('90px');

    segA.classList.remove('active');
    segB.classList.add('active');
    await flushMutations();
    expect(control.getAttribute('data-segmented-animated')).toBe('true');
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('95px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('85px');

    const pressedControl = document.createElement('div');
    pressedControl.className = 'segmented-control';
    setBox(pressedControl, { left: 20, top: 60, width: 160, height: 30 });
    const pillA = document.createElement('button');
    pillA.className = 'coding-agent-pill';
    pillA.setAttribute('aria-pressed', 'true');
    setBox(pillA, { left: 23, top: 63, width: 70, height: 24 });
    const pillB = document.createElement('button');
    pillB.className = 'coding-agent-pill';
    pillB.setAttribute('aria-pressed', 'false');
    setBox(pillB, { left: 95, top: 63, width: 80, height: 24 });
    pressedControl.append(pillA, pillB);
    document.body.appendChild(pressedControl);
    await flushMutations();

    expect(pressedControl.getAttribute('data-segmented-ready')).toBe('true');
    expect(pressedControl.style.getPropertyValue('--segmented-pill-x')).toBe('3px');
    expect(pressedControl.style.getPropertyValue('--segmented-pill-w')).toBe('70px');

    pillA.setAttribute('aria-pressed', 'false');
    pillB.setAttribute('aria-pressed', 'true');
    await flushMutations();

    expect(pressedControl.getAttribute('data-segmented-animated')).toBe('true');
    expect(pressedControl.style.getPropertyValue('--segmented-pill-x')).toBe('75px');
    expect(pressedControl.style.getPropertyValue('--segmented-pill-w')).toBe('80px');
  });

  it('normalizes coordinates under an ancestor CSS scale transform', () => {
    const control = document.createElement('div');
    control.className = 'segmented-control';
    setBox(control, { left: 40, top: 20, width: 100, height: 17 }, { width: 200, height: 34 });
    const btn = document.createElement('button');
    btn.className = 'segmented-btn active';
    setBox(btn, { left: 60, top: 21.5, width: 40, height: 14 }, { width: 80, height: 28 });
    control.appendChild(btn);
    document.body.appendChild(control);

    cleanup = installSegmentedControls();
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('40px');
    expect(control.style.getPropertyValue('--segmented-pill-y')).toBe('3px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('80px');
    expect(control.style.getPropertyValue('--segmented-pill-h')).toBe('28px');
  });

  it('waits for layout when a control starts hidden, then snaps once visible', () => {
    const control = document.createElement('div');
    control.className = 'segmented-control';
    setBox(control, { left: 0, top: 0, width: 0, height: 0 });
    const btn = document.createElement('button');
    btn.className = 'segmented-btn active';
    setBox(btn, { left: 0, top: 0, width: 0, height: 0 });
    control.appendChild(btn);
    document.body.appendChild(control);

    cleanup = installSegmentedControls();
    expect(control.hasAttribute('data-segmented-ready')).toBe(false);

    setBox(control, { left: 10, top: 10, width: 150, height: 34 });
    setBox(btn, { left: 13, top: 13, width: 60, height: 28 });
    FakeResizeObserver.instances[0].trigger(control);

    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('3px');
  });

  it('clears stale pill state while hidden so re-showing snaps to the new active segment', async () => {
    const { control, buttons } = makeControl(['A', 'B'], 0);
    cleanup = installSegmentedControls();
    expect(control.getAttribute('data-segmented-ready')).toBe('true');

    setBox(control, { left: 0, top: 0, width: 0, height: 0 });
    setBox(buttons[0], { left: 0, top: 0, width: 0, height: 0 });
    setBox(buttons[1], { left: 0, top: 0, width: 0, height: 0 });
    FakeResizeObserver.instances[0].trigger(control);
    expect(control.hasAttribute('data-segmented-ready')).toBe(false);

    setBox(control, { left: 100, top: 20, width: 220, height: 34 });
    setBox(buttons[0], { left: 103, top: 23, width: 64, height: 28 });
    setBox(buttons[1], { left: 173, top: 23, width: 68, height: 28 });
    buttons[0].classList.remove('active');
    buttons[1].classList.add('active');
    await flushMutations();

    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('73px');
  });

  it('tracks vertical pill coordinates and animates y transitions on .segmented-control-vertical', async () => {
    const control = document.createElement('div');
    control.className = 'segmented-control segmented-control-vertical';
    const labels = ['None', 'YouTube', 'X', 'TikTok'];
    const buttons = labels.map((label, i) => {
      const btn = document.createElement('button');
      btn.className = `segmented-btn${i === 1 ? ' active' : ''}`;
      btn.textContent = label;
      control.appendChild(btn);
      return btn;
    });
    document.body.appendChild(control);

    setBox(control, { left: 20, top: 40, width: 200, height: 174 });
    buttons.forEach((btn, i) => {
      setBox(btn, { left: 24, top: 44 + i * 42, width: 192, height: 40 });
    });

    cleanup = installSegmentedControls();

    expect(control.getAttribute('data-segmented-ready')).toBe('true');
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('4px');
    expect(control.style.getPropertyValue('--segmented-pill-y')).toBe('46px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('192px');
    expect(control.style.getPropertyValue('--segmented-pill-h')).toBe('40px');

    buttons[1].classList.remove('active');
    buttons[3].classList.add('active');
    await flushMutations();

    expect(control.getAttribute('data-segmented-animated')).toBe('true');
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('4px');
    expect(control.style.getPropertyValue('--segmented-pill-y')).toBe('130px');
    expect(control.style.getPropertyValue('--segmented-pill-w')).toBe('192px');
    expect(control.style.getPropertyValue('--segmented-pill-h')).toBe('40px');
  });

  it('clears pill state and stops observing after cleanup', async () => {
    const { control, buttons } = makeControl(['A', 'B'], 0);
    cleanup = installSegmentedControls();
    expect(control.getAttribute('data-segmented-ready')).toBe('true');

    cleanup();
    cleanup = null;
    expect(control.hasAttribute('data-segmented-ready')).toBe(false);
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('');

    buttons[0].classList.remove('active');
    buttons[1].classList.add('active');
    await flushMutations();

    expect(control.hasAttribute('data-segmented-ready')).toBe(false);
    expect(control.hasAttribute('data-segmented-animated')).toBe(false);
    expect(control.style.getPropertyValue('--segmented-pill-x')).toBe('');
  });
});
