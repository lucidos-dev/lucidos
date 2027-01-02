import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  bodyInRun, closeWithRun, endRun, inRun, onRunEnd, pageInterval, pageTimeout, runInterval, runLock, runSignal, runTimeout,
  startRun, whileRun,
} from './workspaceRun';

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const switchRun = () => { endRun(); startRun(); };

afterEach(() => {
  if (runSignal().aborted) startRun();
});

describe('inRun', () => {
  it('passes a value and an error through while the run lives', async () => {
    await expect(inRun(Promise.resolve(7))).resolves.toBe(7);
    await expect(inRun(Promise.reject(new Error('no')))).rejects.toThrow('no');
  });

  it.each(['resolves', 'rejects'])('never continues when the work %s after the run ended', async (outcome) => {
    let finish!: () => void;
    const work = new Promise<void>((resolve, reject) => {
      finish = outcome === 'resolves' ? resolve : () => reject(new Error('late'));
    });
    const after = vi.fn();
    void inRun(work).then(after, after).finally(after);
    switchRun();
    finish();
    await settle();
    expect(after).not.toHaveBeenCalled();
  });

  it('never continues when asked between two runs', async () => {
    endRun();
    const after = vi.fn();
    void inRun(Promise.resolve()).then(after, after);
    startRun();
    await settle();
    expect(after).not.toHaveBeenCalled();
  });
});

it('never continues a file read that finishes after the run ended', async () => {
  const after = vi.fn();
  void inRun(new Blob(['text']).arrayBuffer()).then(after, after);
  void inRun(new Blob(['text']).text()).then(after, after);
  switchRun();
  await settle();
  expect(after).not.toHaveBeenCalled();
  await expect(inRun(new Blob(['text']).text())).resolves.toBe('text');
});

it('does not deliver the body of an old answer read in a new run', async () => {
  const response = bodyInRun(new Response('old'));
  switchRun();
  const after = vi.fn();
  void response.text().then(after, after);
  await settle();
  expect(after).not.toHaveBeenCalled();
});

it('does not deliver a copy of an old answer read in a new run', async () => {
  const response = bodyInRun(new Response('old'));
  const copy = response.clone();
  await expect(bodyInRun(new Response('kept')).clone().text()).resolves.toBe('kept');
  switchRun();
  const after = vi.fn();
  void copy.text().then(after, after);
  void response.clone().clone().text().then(after, after);
  await settle();
  expect(after).not.toHaveBeenCalled();
});

it('refuses a second run while one lives', () => {
  expect(startRun).toThrow('has not ended');
});

describe('timers', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it('stops run timers at the end of the run and keeps page timers', () => {
    const fired: string[] = [];
    runTimeout(() => fired.push('run timeout'), 10);
    runInterval(() => fired.push('run interval'), 10);
    pageTimeout(() => fired.push('page timeout'), 10);
    const page = pageInterval(() => fired.push('page interval'), 10);
    switchRun();
    vi.advanceTimersByTime(25);
    clearInterval(page);
    expect(fired).toEqual(['page timeout', 'page interval', 'page interval']);
    expect(vi.getTimerCount()).toBe(0);
  });

  it('clears like the timers of the browser', () => {
    const fired = vi.fn();
    clearTimeout(runTimeout(fired, 10));
    clearInterval(runInterval(fired, 10));
    vi.advanceTimersByTime(50);
    expect(fired).not.toHaveBeenCalled();
  });
});

describe('resources', () => {
  it('closes what the run opened and silences its listeners', () => {
    const resource = { close: vi.fn() };
    const listener = vi.fn();
    const heard = whileRun(listener);
    const ended = vi.fn();
    const removed = vi.fn();
    closeWithRun(resource);
    onRunEnd(ended);
    onRunEnd(removed)();
    heard();
    switchRun();
    heard();
    expect(resource.close).toHaveBeenCalledOnce();
    expect(listener).toHaveBeenCalledOnce();
    expect(ended).toHaveBeenCalledOnce();
    expect(removed).not.toHaveBeenCalled();
  });

  it('closes at once what is opened after the run ended', () => {
    endRun();
    const resource = { close: vi.fn() };
    closeWithRun(resource);
    expect(resource.close).toHaveBeenCalledOnce();
  });

  it.each([2, 3])('aborts an XHR still loading at readyState %s', (readyState) => {
    const request = closeWithRun({ abort: vi.fn(), readyState, DONE: 4 });
    const done = closeWithRun({ abort: vi.fn(), readyState: 4, DONE: 4 });
    closeWithRun({ close: vi.fn() });
    switchRun();
    expect(request.abort).toHaveBeenCalledOnce();
    expect(done.abort).not.toHaveBeenCalled();
  });

  it('aborts a FileReader that is still reading, not one that is done', () => {
    const reader = closeWithRun({ abort: vi.fn(), readyState: 1, DONE: 2 });
    const done = closeWithRun({ abort: vi.fn(), readyState: 2, DONE: 2 });
    switchRun();
    expect(reader.abort).toHaveBeenCalledOnce();
    expect(done.abort).not.toHaveBeenCalled();
  });

  it('forgets a resource that closed itself', () => {
    const closed = { close: vi.fn(), readyState: 1 };
    closeWithRun(closed);
    closed.readyState = 2;
    closeWithRun({ close: vi.fn() });
    endRun();
    expect(closed.close).not.toHaveBeenCalled();
  });
});

describe('runLock', () => {
  beforeEach(() => {
    const queue = new Map<string, Promise<unknown>>();
    vi.stubGlobal('navigator', {
      locks: {
        request: (name: string, options: LockOptions, body: (lock: Lock) => unknown) => {
          const mine = (queue.get(name) ?? Promise.resolve()).then(() => {
            options.signal?.throwIfAborted();
            return body({ name, mode: 'exclusive' });
          });
          queue.set(name, mine.catch(() => {}));
          return mine;
        },
      },
    });
  });
  afterEach(() => { vi.unstubAllGlobals(); });

  it('gives the answer or the error of its body', async () => {
    await expect(runLock('a', {}, () => 5)).resolves.toBe(5);
    await expect(runLock('a', {}, () => { throw new Error('no'); })).rejects.toThrow('no');
  });

  it('releases the lock of a body that still waits, so a new run can take it', async () => {
    const after = vi.fn();
    void runLock('a', {}, () => new Promise<void>(() => {})).then(after, after);
    await settle();
    switchRun();
    await expect(runLock('a', {}, () => 'taken')).resolves.toBe('taken');
    expect(after).not.toHaveBeenCalled();
  });

  it('never runs the body of a request the run left behind', async () => {
    let free!: () => void;
    void navigator.locks.request('a', {}, () => new Promise<void>((resolve) => { free = resolve; }));
    await settle();
    const body = vi.fn();
    void runLock('a', {}, body);
    switchRun();
    free();
    await settle();
    expect(body).not.toHaveBeenCalled();
  });
});
