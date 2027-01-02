// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { ComponentType } from 'preact';

const reloadForStaleChunk = vi.fn(() => true);
vi.mock('../hooks/sw-update', () => ({ reloadForStaleChunk: () => reloadForStaleChunk() }));
const postClientLog = vi.fn();
vi.mock('./clientLog', () => ({
  postClientLog: (...args: unknown[]) => postClientLog(...args),
}));

import { importedChunkOf, chunkGroup, lazyComponent, lazyModule, whenLoaded } from './lazyComponent';
import { showToast } from '../store/store';
import { endRun, startRun } from '../store/workspaceRun';

vi.mock('../store/store', () => ({ showToast: vi.fn() }));

describe('importedChunkOf', () => {
  it('reads the chunk out of the loader Vite builds', () => {
    const built = '()=>Te(()=>import("./WidgetMenu-uwJKaJJ3.js"),__vite__mapDeps([0,1]),import.meta.url).then(e=>e.WidgetMenuItems)';
    expect(importedChunkOf({ toString: () => built } as () => unknown)).toBe('./WidgetMenu-uwJKaJJ3.js');
  });

  it('is null for a loader that imports nothing itself', () => {
    expect(importedChunkOf(() => Promise.resolve(null))).toBeNull();
  });
});

describe('lazyComponent.preload', () => {
  beforeEach(() => reloadForStaleChunk.mockReset().mockReturnValue(true));

  it('resolves true once the component is in memory', async () => {
    const Lazy = lazyComponent(() => Promise.resolve(() => null));
    await expect(Lazy.preload()).resolves.toBe(true);
    await expect(Lazy.preload()).resolves.toBe(true);
  });

  it('loads once, however often it is asked', async () => {
    const Body = () => null;
    const loader = vi.fn(() => Promise.resolve(Body));
    const Lazy = lazyComponent(loader);
    await Promise.all([Lazy.preload(), Lazy.preload()]);
    await Lazy.preload();
    expect(loader).toHaveBeenCalledTimes(1);
  });

  it('renders the loaded component once preloaded, with no null frame', async () => {
    const Body = () => null;
    const Lazy = lazyComponent(() => Promise.resolve(Body));
    await Lazy.preload();
    const vnode = (Lazy as (props: object) => { type: unknown } | null)({});
    expect(vnode?.type).toBe(Body);
  });

  it('resolves on a failed load and takes the stale-chunk reload', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const Lazy = lazyComponent(() => Promise.reject(new Error('404')));
    await expect(Lazy.preload()).resolves.toBe(false);
    expect(reloadForStaleChunk).toHaveBeenCalledTimes(1);
    error.mockRestore();
  });

  it('posts the failure to the engine log', async () => {
    postClientLog.mockClear();
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const Lazy = lazyComponent(() => Promise.reject(new SyntaxError('Unexpected end of script')));
    await Lazy.preload();
    expect(postClientLog).toHaveBeenCalledTimes(1);
    expect(postClientLog).toHaveBeenCalledWith('chunk', 'load_failed', {
      message: 'SyntaxError: Unexpected end of script',
      importedChunk: null,
    });
    error.mockRestore();
  });

  function failingBuiltLoader() {
    return Object.assign(
      () => Promise.reject(new TypeError('Importing a module script failed.')),
      { toString: () => '()=>Te(()=>import("./doesNotExist-AbC123.js"),[],import.meta.url)' },
    );
  }

  it('names the imported chunk, and probes it once the failure is shown', async () => {
    postClientLog.mockClear();
    reloadForStaleChunk.mockReturnValueOnce(false);
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response('gone', { status: 404, headers: { 'content-type': 'text/plain' } }),
    );
    await lazyComponent(failingBuiltLoader()).preload();
    await vi.waitFor(() => expect(postClientLog).toHaveBeenCalledTimes(2));
    expect(postClientLog.mock.calls[0][2]).toMatchObject({ importedChunk: './doesNotExist-AbC123.js' });
    expect(String(fetchSpy.mock.calls[0][0])).toMatch(/\/assets\/doesNotExist-AbC123\.js$/);
    expect(postClientLog.mock.calls[1]).toEqual(['chunk', 'probe', expect.objectContaining({
      importedChunk: './doesNotExist-AbC123.js',
      status: 404,
      contentType: 'text/plain',
      bytes: 4,
    })]);
    fetchSpy.mockRestore();
    error.mockRestore();
  });

  it('does not probe a failure the reload takes over', async () => {
    postClientLog.mockClear();
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const fetchSpy = vi.spyOn(globalThis, 'fetch');
    await lazyComponent(failingBuiltLoader()).preload();
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(postClientLog).toHaveBeenCalledTimes(1);
    fetchSpy.mockRestore();
    error.mockRestore();
  });

  it('retries after a failure, since the next ask may find the chunk', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const Body = () => null;
    const loader = vi.fn()
      .mockReturnValueOnce(Promise.reject(new Error('404')))
      .mockReturnValueOnce(Promise.resolve(Body));
    const Lazy = lazyComponent(loader);
    await Lazy.preload();
    await Lazy.preload();
    expect(loader).toHaveBeenCalledTimes(2);
    error.mockRestore();
  });

  it('keeps a failed speculative prefetch silent, without reloading or toasting', async () => {
    postClientLog.mockClear();
    reloadForStaleChunk.mockClear();
    vi.mocked(showToast).mockClear();
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const fetchSpy = vi.spyOn(globalThis, 'fetch');

    const Lazy = lazyComponent(failingBuiltLoader());
    await expect(Lazy.prefetch()).resolves.toBe(false);

    expect(reloadForStaleChunk).not.toHaveBeenCalled();
    expect(showToast).not.toHaveBeenCalled();
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(postClientLog).toHaveBeenCalledWith('chunk', 'prefetch_failed', {
      message: 'TypeError: Importing a module script failed.',
      importedChunk: './doesNotExist-AbC123.js',
    });

    fetchSpy.mockRestore();
    warn.mockRestore();
  });

  it('escalates an in-flight speculative prefetch when an on-demand preload joins it', async () => {
    postClientLog.mockClear();
    reloadForStaleChunk.mockClear();
    vi.mocked(showToast).mockClear();
    reloadForStaleChunk.mockReturnValueOnce(false);
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});

    let rejectLoad!: (err: Error) => void;
    const loader = vi.fn(() => new Promise<ComponentType>(() => {}).catch(() => null as unknown as ComponentType));
    loader.mockImplementationOnce(() => new Promise<ComponentType>((_res, rej) => { rejectLoad = rej; }));

    const Lazy = lazyComponent(loader);
    const speculative = Lazy.prefetch();
    const onDemand = Lazy.preload();
    expect(loader).toHaveBeenCalledTimes(1);

    rejectLoad(new Error('404'));
    await expect(speculative).resolves.toBe(false);
    await expect(onDemand).resolves.toBe(false);

    expect(reloadForStaleChunk).toHaveBeenCalledTimes(1);
    expect(showToast).toHaveBeenCalledWith('Failed to load. Refresh the page to try again.', 'error');
    error.mockRestore();
  });

  it('allows an on-demand preload to succeed after a speculative prefetch failed', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const Body = () => null;
    const loader = vi.fn()
      .mockReturnValueOnce(Promise.reject(new Error('transient')))
      .mockReturnValueOnce(Promise.resolve(Body));
    const Lazy = lazyComponent(loader);

    await expect(Lazy.prefetch()).resolves.toBe(false);
    await expect(Lazy.preload()).resolves.toBe(true);
    expect(Lazy.isLoaded()).toBe(true);
    expect(loader).toHaveBeenCalledTimes(2);
    warn.mockRestore();
  });

  it('triggers on-demand recovery instead of rendering unstyled after a CSS prefetch failure', async () => {
    postClientLog.mockClear();
    reloadForStaleChunk.mockReturnValueOnce(false);
    vi.mocked(showToast).mockClear();
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const Body = () => null;
    const loader = vi.fn()
      .mockReturnValueOnce(Promise.reject(new Error('Unable to preload CSS for /assets/View.css')))
      .mockReturnValueOnce(Promise.resolve(Body));
    const Lazy = lazyComponent(loader);

    await expect(Lazy.prefetch()).resolves.toBe(false);
    expect(reloadForStaleChunk).not.toHaveBeenCalled();

    const retry = Lazy.preload();
    expect(reloadForStaleChunk).not.toHaveBeenCalled();
    expect(showToast).not.toHaveBeenCalled();
    await expect(retry).resolves.toBe(false);
    expect(loader).toHaveBeenCalledTimes(1);
    expect(Lazy.isLoaded()).toBe(false);
    expect(reloadForStaleChunk).toHaveBeenCalledTimes(1);
    expect(showToast).toHaveBeenCalledWith('Failed to load. Refresh the page to try again.', 'error');
    expect(postClientLog).toHaveBeenCalledWith('chunk', 'load_failed', expect.objectContaining({
      message: 'Error: Unable to preload CSS for /assets/View.css',
    }));

    warn.mockRestore();
    error.mockRestore();
  });
});

describe('whenLoaded', () => {
  const settle = () => new Promise((r) => setTimeout(r, 0));
  const pointerdown = (target: EventTarget) =>
    ({ type: 'pointerdown', target }) as unknown as PointerEvent;

  function fakeDocument() {
    let listener: ((e: PointerEvent) => void) | null = null;
    return {
      doc: {
        addEventListener: (_t: string, fn: (e: PointerEvent) => void) => { listener = fn; },
        removeEventListener: () => { listener = null; },
      } as unknown as Document,
      press: (target: EventTarget) => listener?.(pointerdown(target)),
    };
  }

  it('runs the open once the chunk is in memory', async () => {
    const { doc } = fakeDocument();
    const open = vi.fn();
    whenLoaded(lazyComponent(() => Promise.resolve(() => null)), open, {} as Element, doc);
    await settle();
    expect(open).toHaveBeenCalledTimes(1);
  });

  it('opens at once, inside the press, when the chunk is already in memory', async () => {
    const { doc } = fakeDocument();
    const lazy = lazyComponent(() => Promise.resolve(() => null));
    expect(lazy.isLoaded()).toBe(false);
    await lazy.preload();
    expect(lazy.isLoaded()).toBe(true);
    const open = vi.fn();
    const handle = whenLoaded(lazy, open, {} as Element, doc);
    expect(open).toHaveBeenCalledTimes(1);
    expect(handle.pending).toBe(false);
  });

  it('never opens once cancelled, so a second press can take the open back', async () => {
    const { doc } = fakeDocument();
    const open = vi.fn();
    const handle = whenLoaded(lazyComponent(() => Promise.resolve(() => null)), open, {} as Element, doc);
    handle.cancel();
    await settle();
    expect(open).not.toHaveBeenCalled();
  });

  it('is cancelled by a press anywhere but its own trigger', async () => {
    const { doc, press } = fakeDocument();
    const trigger = { contains: (n: unknown) => n === trigger } as unknown as Element;
    const open = vi.fn();
    const handle = whenLoaded(lazyComponent(() => Promise.resolve(() => null)), open, trigger, doc);
    press(trigger);
    expect(handle.pending, 'a press on the trigger is left to its own handler').toBe(true);
    press({} as EventTarget);
    await settle();
    expect(open).not.toHaveBeenCalled();
  });

  it('never opens a surface whose chunk failed to load', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const { doc } = fakeDocument();
    const open = vi.fn();
    const handle = whenLoaded(lazyComponent(() => Promise.reject(new Error('404'))), open, {} as Element, doc);
    await settle();
    expect(open).not.toHaveBeenCalled();
    expect(handle.pending).toBe(false);
    error.mockRestore();
  });

  it('reports it is no longer pending, however it ended', async () => {
    const { doc, press } = fakeDocument();
    const trigger = { contains: () => false } as unknown as Element;
    const never = new Promise<ComponentType>(() => {});
    const cancelled = whenLoaded(lazyComponent(() => never), vi.fn(), trigger, doc);
    press({} as EventTarget);
    expect(cancelled.pending).toBe(false);
    const opened = whenLoaded(lazyComponent(() => Promise.resolve(() => null)), vi.fn(), trigger, doc);
    await settle();
    expect(opened.pending).toBe(false);
  });
});

describe('chunkGroup', () => {
  function part(loads: boolean) {
    let loaded = false;
    const preload = vi.fn(async () => { loaded = loads; return loads; });
    return { preload, isLoaded: () => loaded };
  }

  it('loads the first part alone, and the rest once it has', async () => {
    const parts = [part(true), part(true), part(true)];
    const group = chunkGroup(parts[0], parts[1], parts[2]);
    expect(group.isLoaded()).toBe(false);
    expect(await group.preload()).toBe(true);
    expect(parts.every((p) => p.preload.mock.calls.length === 1)).toBe(true);
    expect(group.isLoaded()).toBe(true);
  });

  it('asks nothing more after the first part fails, so one failure reports once', async () => {
    const parts = [part(false), part(true), part(true)];
    const group = chunkGroup(parts[0], parts[1], parts[2]);
    expect(await group.preload()).toBe(false);
    expect(parts[1].preload).not.toHaveBeenCalled();
    expect(parts[2].preload).not.toHaveBeenCalled();
    expect(group.isLoaded()).toBe(false);
  });

  it('uses silent prefetch on every part when prefetched', async () => {
    const makePart = () => {
      let loaded = false;
      return {
        preload: vi.fn(async () => { loaded = true; return true; }),
        prefetch: vi.fn(async () => { loaded = true; return true; }),
        isLoaded: () => loaded,
      };
    };
    const parts = [makePart(), makePart()];
    const group = chunkGroup(parts[0], parts[1]);
    expect(await group.prefetch?.()).toBe(true);
    expect(parts[0].prefetch).toHaveBeenCalledTimes(1);
    expect(parts[1].prefetch).toHaveBeenCalledTimes(1);
    expect(parts[0].preload).not.toHaveBeenCalled();
    expect(parts[1].preload).not.toHaveBeenCalled();
  });
});

describe('lazyModule', () => {
  it('holds the module once loaded, and refuses a read before', async () => {
    const mod = { answer: 42 };
    const lazy = lazyModule(() => Promise.resolve(mod));
    expect(lazy.isLoaded()).toBe(false);
    expect(() => lazy.get()).toThrow(/before it loaded/);
    await expect(lazy.preload()).resolves.toBe(true);
    expect(lazy.isLoaded()).toBe(true);
    expect(lazy.get()).toBe(mod);
  });

  it('shares the stale-chunk handling of a lazy component', async () => {
    reloadForStaleChunk.mockClear();
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const lazy = lazyModule(() => Promise.reject(new Error('404')));
    await expect(lazy.preload()).resolves.toBe(false);
    expect(reloadForStaleChunk).toHaveBeenCalledTimes(1);
    expect(lazy.isLoaded()).toBe(false);
    error.mockRestore();
  });
});

describe('a page that leaves its workspace during a lazy import', () => {
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

  it('never continues the caller, and keeps the code for the next workspace', async () => {
    let finish!: (module: { word: string }) => void;
    const lazy = lazyModule(() => new Promise<{ word: string }>((resolve) => { finish = resolve; }));
    const after = vi.fn();
    void lazy.preload().then(after, after);
    endRun();
    startRun();
    const next = lazy.preload();
    finish({ word: 'hello' });
    await expect(next).resolves.toBe(true);
    await settle();
    expect(after).not.toHaveBeenCalled();
    expect(lazy.get().word).toBe('hello');
  });

  it('shows no message from the workspace it left when the import fails', async () => {
    vi.mocked(showToast).mockClear();
    reloadForStaleChunk.mockReset().mockReturnValue(false);
    let fail!: (error: Error) => void;
    const lazy = lazyModule(() => new Promise<never>((_resolve, reject) => { fail = reject; }));
    void lazy.preload();
    endRun();
    startRun();
    fail(new Error('gone'));
    await settle();
    expect(showToast).not.toHaveBeenCalled();
    expect(reloadForStaleChunk).not.toHaveBeenCalled();
  });
});
