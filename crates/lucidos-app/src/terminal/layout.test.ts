// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { hostCanFit, waitForPaneSettle } from './layout';

function sizedHost(width: number, height: number): HTMLDivElement {
  const el = document.createElement('div');
  Object.defineProperty(el, 'clientWidth', { value: width, configurable: true });
  Object.defineProperty(el, 'clientHeight', { value: height, configurable: true });
  return el;
}

describe('hostCanFit', () => {
  afterEach(() => { document.body.innerHTML = ''; });

  it('is true when the host has positive dimensions and is not in a collapsed pane', () => {
    const host = sizedHost(400, 300);
    document.body.appendChild(host);
    expect(hostCanFit(host)).toBe(true);
  });

  it('is false when width or height is zero', () => {
    expect(hostCanFit(sizedHost(0, 300))).toBe(false);
    expect(hostCanFit(sizedHost(400, 0))).toBe(false);
  });

  it('is false when an ancestor pane is collapsed', () => {
    const pane = document.createElement('div');
    pane.className = 'pane pane-content pane-collapsed';
    const host = sizedHost(400, 300);
    pane.appendChild(host);
    document.body.appendChild(pane);
    expect(hostCanFit(host)).toBe(false);
  });
});

describe('waitForPaneSettle', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => {
    vi.useRealTimers();
    document.body.innerHTML = '';
  });

  it('resolves immediately when the pane is not animating and the host already has room', async () => {
    const host = sizedHost(600, 400);
    document.body.appendChild(host);
    const controller = new AbortController();
    let done = false;
    const p = waitForPaneSettle(host, controller.signal).then(() => { done = true; });
    await Promise.resolve();
    expect(done).toBe(true);
    await p;
  });

  it('waits for the content pane flex transition before resolving', async () => {
    const split = document.createElement('div');
    split.className = 'split-layout pane-animate';
    const pane = document.createElement('div');
    pane.className = 'pane pane-content';
    const host = sizedHost(40, 400);
    pane.appendChild(host);
    split.appendChild(pane);
    document.body.appendChild(split);

    const controller = new AbortController();
    let done = false;
    const p = waitForPaneSettle(host, controller.signal).then(() => { done = true; });

    await Promise.resolve();
    expect(done).toBe(false);

    const ev = new Event('transitionend') as TransitionEvent;
    Object.defineProperty(ev, 'propertyName', { value: 'flex-grow' });
    pane.dispatchEvent(ev);
    await vi.runAllTimersAsync();
    await p;
    expect(done).toBe(true);
  });

  it('falls back to the scaled timer if transitionend never fires', async () => {
    const split = document.createElement('div');
    split.className = 'split-layout pane-animate';
    const pane = document.createElement('div');
    pane.className = 'pane pane-content';
    const host = sizedHost(40, 400);
    pane.appendChild(host);
    split.appendChild(pane);
    document.body.appendChild(split);

    const controller = new AbortController();
    let done = false;
    const p = waitForPaneSettle(host, controller.signal).then(() => { done = true; });

    await vi.advanceTimersByTimeAsync(100);
    expect(done).toBe(false);

    await vi.advanceTimersByTimeAsync(400);
    await p;
    expect(done).toBe(true);
  });

  it('resolves promptly when aborted', async () => {
    const split = document.createElement('div');
    split.className = 'split-layout pane-animate';
    const pane = document.createElement('div');
    pane.className = 'pane pane-content';
    const host = sizedHost(40, 400);
    pane.appendChild(host);
    split.appendChild(pane);
    document.body.appendChild(split);

    const controller = new AbortController();
    const p = waitForPaneSettle(host, controller.signal);
    controller.abort();
    await p;
  });
});
