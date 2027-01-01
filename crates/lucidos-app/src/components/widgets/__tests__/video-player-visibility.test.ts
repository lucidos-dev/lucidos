// @ts-expect-error: Vitest provides Node APIs without project Node types
import { readFileSync } from 'node:fs';
// @ts-expect-error: jsdom is available at runtime without project declarations
import { JSDOM } from 'jsdom';
import { afterEach, describe, expect, it, vi } from 'vitest';

const html = readFileSync(new URL('../../../../../../system-widgets/lucidos-video-player/index.html', import.meta.url), 'utf8');
const soundHtml = readFileSync(new URL('../../../../../../system-widgets/lucidos-sound-player/index.html', import.meta.url), 'utf8');
let dom: { window: Window & typeof globalThis };
afterEach(() => { dom?.window.close(); vi.useRealTimers(); });

function setup(readyState = 2, clip = 'artifacts/sample.mp4', startOnScreen = true, intent = true, posterFails = false, dimensions = { width: 1080, height: 1920 }) {
  dom = new JSDOM(html, { runScripts: 'outside-only' });
  const { window } = dom;
  const video = window.document.querySelector('video')!;
  let intersect!: (entries: { isIntersecting: boolean }[]) => void;
  let visibility!: (visible: boolean) => void;
  Object.defineProperties(video, {
    readyState: { get: () => readyState, configurable: true },
    load: { value: () => { readyState = 0; } },
    duration: { get: () => 120, configurable: true },
    paused: { get: () => true, configurable: true },
    seekable: { value: { length: 1, start: () => 0, end: () => 120 }, configurable: true },
    currentTime: { value: 61, writable: true, configurable: true },
  });
  const play = vi.spyOn(video, 'play').mockResolvedValue();
  const poster = vi.fn().mockImplementation(() => posterFails
    ? Promise.reject(new Error('CORS refused'))
    : Promise.resolve({ poster: 'data:image/jpeg;base64,cG9zdGVy', ...dimensions, duration: 120 }));
  const preferSize = vi.fn();
  const toast = vi.fn();
  const pause = vi.spyOn(video, 'pause').mockImplementation(() => {});
  const displays: string[] = [];
  Object.defineProperty(video, 'offsetHeight', {
    get: () => { displays.push(video.style.display); return 100; },
  });
  Object.assign(window, {
    IntersectionObserver: class {
      constructor(callback: typeof intersect) { intersect = callback; }
      observe(target: Element) { expect(target).toBe(video); }
    },
    lucidos: {
      params: () => ({ clip }),
      data: { url: (path: string) => '/data/' + path },
      media: { poster },
      ui: { applyPreferences() {}, watchPreferences() {}, toast, preferSize },
      widget: { onVisibility(callback: typeof visibility) { visibility = callback; } },
    },
  });
  const script = [...window.document.scripts].find(s => s.textContent?.includes('const video'))!;
  window.eval(script.textContent!);
  if (startOnScreen) intersect([{ isIntersecting: true }]);
  if (intent) window.document.querySelector<HTMLButtonElement>('#play')!.click();
  if (intent) video.dispatchEvent(new window.Event('loadedmetadata'));
  return { window, video, pause, play, poster, toast, preferSize, displays, intersect: (visible: boolean) => intersect([{ isIntersecting: visible }]), visibility: (visible: boolean) => visibility(visible) };
}

describe('built-in video player sizing', () => {
  it.each([
    [1080, 1920, 'tall', true],
    [1920, 1080, 'medium', false],
    [1080, 1080, 'medium', false],
  ])('uses %d×%d poster dimensions to suggest %s', async (width, height, size, portrait) => {
    const s = setup(0, undefined, true, true, false, { width, height });
    await vi.waitFor(() => expect(s.preferSize).toHaveBeenCalledExactlyOnceWith(size));
    expect(s.window.document.querySelector('.player')!.classList.contains('is-portrait')).toBe(portrait);
  });

  it('does not suggest a size without a poster', async () => {
    const s = setup(0, undefined, true, false, true);
    await vi.waitFor(() => expect(s.window.document.querySelector<HTMLElement>('.stage')!.title).toMatch(/Preview unavailable/));
    expect(s.preferSize).not.toHaveBeenCalled();
  });
});

describe('built-in player round buttons', () => {
  function touchBox(page: string, selector: string) {
    const css = page.match(/<style>([\s\S]*?)<\/style>/)![1];
    const box: Record<string, string> = { 'min-height': 'var(--icon-tap-target)' };
    for (const scope of [css.replace(/@media[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}/g, ''),
      ...[...css.matchAll(/@media \(pointer: coarse\)\s*\{((?:[^{}]*\{[^{}]*\})*[^{}]*)\}/g)].map(m => m[1])]) {
      for (const [, selectors, body] of scope.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
        if (!selectors.split(',').map(s => s.trim()).includes(selector)) continue;
        for (const [, prop, value] of body.matchAll(/([\w-]+):\s*([^;]+);/g)) box[prop] = value.trim();
      }
    }
    return box;
  }

  it.each([
    ['video', html, '.play'],
    ['video', html, '.full'],
    ['sound', soundHtml, '.play'],
  ])('keeps the %s player %s round under the touch tap height', (_player, page, selector) => {
    const box = touchBox(page, selector);
    expect(box.width).toBe(box.height);
    expect(box.height).toBe(box['min-height']);
  });
});

describe('built-in video player visibility', () => {
  it('lets go of its media offscreen and reloads it at the same position on return', () => {
    const s = setup();
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=0.001');
    s.intersect(false);
    expect(s.pause).toHaveBeenCalledOnce();
    expect(s.video.hasAttribute('src')).toBe(false);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=61');
    expect(s.displays).toEqual([]);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=61');
  });

  it('keeps its position when it leaves again before the reload has metadata', () => {
    const s = setup();
    s.intersect(true);
    s.intersect(false);
    s.video.currentTime = 0;
    s.intersect(true);
    s.intersect(false);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=61');
  });

  it('seeks a clip with its own fragment back to its position at the metadata', () => {
    const s = setup(2, 'artifacts/sample.mp4#xywh=0,0,10,10');
    s.intersect(true);
    s.intersect(false);
    s.video.currentTime = 0;
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#xywh=0,0,10,10');
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    expect(s.video.currentTime).toBe(61);
  });

  it('keeps the position of a clip with its own fragment until it can seek there', () => {
    const s = setup(2, 'artifacts/sample.mp4#xywh=0,0,10,10');
    s.intersect(true);
    s.intersect(false);
    s.video.currentTime = 0;
    s.intersect(true);
    const ranges = { length: 1, start: () => 0, end: () => 120 };
    Object.defineProperty(s.video, 'seekable', { value: { length: 0 }, configurable: true });
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    expect(s.video.currentTime).toBe(0);
    Object.defineProperty(s.video, 'seekable', { value: ranges });
    s.video.dispatchEvent(new s.window.Event('canplay'));
    expect(s.video.currentTime).toBe(61);
  });

  it.each([
    ['artifacts/sample.mp4#t=30', '/data/artifacts/sample.mp4#t=30'],
    ['artifacts/sample.mp4', '/data/artifacts/sample.mp4#t=0.001'],
  ])('keeps the start of %s when it leaves before its metadata', (clip, src) => {
    const s = setup(0, clip);
    s.intersect(false);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe(src);
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    s.video.dispatchEvent(new s.window.Event('canplay'));
    expect(s.video.currentTime).toBe(61);
  });

  it('lets a scrub before the clip can seek win over its old position', () => {
    const s = setup(2, 'artifacts/sample.mp4#xywh=0,0,10,10');
    s.intersect(true);
    s.intersect(false);
    s.intersect(true);
    Object.defineProperty(s.video, 'seekable', { value: { length: 0 }, configurable: true });
    Object.defineProperty(s.video, 'readyState', { get: () => 1 });
    let position = 0;
    Object.defineProperty(s.video, 'currentTime', {
      get: () => position,
      set: (target: number) => { if (s.video.seekable.length) position = target; },
    });
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    const scrub = s.window.document.querySelector<HTMLInputElement>('#scrub')!;
    scrub.value = '10';
    scrub.dispatchEvent(new s.window.Event('input'));
    Object.defineProperty(s.video, 'seekable', { value: { length: 1, start: () => 0, end: () => 120 } });
    s.video.dispatchEvent(new s.window.Event('canplay'));
    expect(s.video.currentTime).toBe(10);
  });

  it('never loads a clip that starts offscreen until it comes on screen', () => {
    const s = setup(0, 'artifacts/sample.mp4', false, false);
    expect(s.video.hasAttribute('src')).toBe(false);
    s.intersect(false);
    s.visibility(true);
    expect(s.video.hasAttribute('src')).toBe(false);
    s.intersect(true);
    s.window.document.querySelector<HTMLButtonElement>('#play')!.click();
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=0.001');
  });

  it('lets go while the host hides it and reloads once it is shown and on screen', () => {
    const s = setup();
    s.visibility(false);
    expect(s.pause).toHaveBeenCalledOnce();
    expect(s.video.hasAttribute('src')).toBe(false);
    s.intersect(false);
    s.visibility(true);
    expect(s.video.hasAttribute('src')).toBe(false);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=61');
  });

  it('ignores the error event of a released clip', () => {
    const s = setup();
    s.intersect(false);
    s.video.dispatchEvent(new s.window.Event('error'));
    expect(s.window.document.querySelector('.error')).toBeNull();
  });

  it('repaints on document visibility and page restoration', () => {
    const s = setup();
    Object.defineProperty(s.window.document, 'visibilityState', { value: 'visible', configurable: true });
    s.window.document.dispatchEvent(new s.window.Event('visibilitychange'));
    s.window.dispatchEvent(new s.window.Event('pageshow'));
    expect(s.displays).toEqual(['none', 'none']);
    expect(s.video.style.display).toBe('');
    expect(s.video.currentTime).toBeCloseTo(61.002);
    const scrub = s.window.document.querySelector<HTMLInputElement>('#scrub')!;
    expect(Number(scrub.value)).toBeCloseTo(61.002);
    expect(s.window.document.querySelector('#time')!.textContent).toBe('1:01 / 2:00');
    Object.defineProperty(s.window.document, 'visibilityState', { value: 'hidden' });
    s.window.document.dispatchEvent(new s.window.Event('visibilitychange'));
    expect(s.displays).toHaveLength(2);
  });

  it.each(['fullscreen', 'picture-in-picture'])('leaves native %s playback alone', mode => {
    const s = setup();
    Object.defineProperty(s.video, 'webkitPresentationMode', { value: mode });
    s.intersect(false);
    s.visibility(false);
    s.intersect(true);
    s.visibility(true);
    s.window.dispatchEvent(new s.window.Event('pageshow'));
    expect(s.pause).not.toHaveBeenCalled();
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=0.001');
    expect(s.displays).toHaveLength(0);
  });

  it.each([
    ['webkitpresentationmodechanged', 'video'],
    ['webkitendfullscreen', 'video'],
    ['leavepictureinpicture', 'video'],
    ['fullscreenchange', 'document'],
  ])('lets go once native playback ends out of sight (%s)', (event, target) => {
    const s = setup();
    Object.defineProperty(s.video, 'webkitPresentationMode', { value: 'picture-in-picture', configurable: true });
    s.intersect(false);
    expect(s.video.hasAttribute('src')).toBe(true);
    Object.defineProperty(s.video, 'webkitPresentationMode', { value: 'inline' });
    (target === 'video' ? s.video : s.window.document).dispatchEvent(new s.window.Event(event));
    expect(s.video.hasAttribute('src')).toBe(false);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=61');
  });

  it('keeps the media when native playback ends on screen', () => {
    const s = setup();
    s.video.dispatchEvent(new s.window.Event('webkitpresentationmodechanged'));
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=0.001');
  });

  it('repaints unseekable media without rewinding it', () => {
    const s = setup();
    Object.defineProperty(s.video, 'seekable', { value: { length: 0 } });
    s.window.dispatchEvent(new s.window.Event('pageshow'));
    expect(s.displays).toEqual(['none']);
    expect(s.video.currentTime).toBe(61);
  });

  it('repaints without seeking before metadata is ready', () => {
    const s = setup(0);
    s.window.dispatchEvent(new s.window.Event('pageshow'));
    expect(s.displays).toEqual(['none']);
    expect(s.video.currentTime).toBe(61);
  });
});


describe('built-in video player intent', () => {
  it('draws a bounded poster and duration while visible idle media stays unloaded', async () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    await Promise.resolve();
    expect(s.poster).toHaveBeenCalledWith('artifacts/sample.mp4', { maxSize: expect.any(Number) });
    expect(s.video.hasAttribute('src')).toBe(false);
    expect(s.video.readyState).toBe(0);
    expect(s.window.document.querySelector('img')!.src).toContain('data:image/jpeg');
    expect(s.window.document.querySelector('#player')!.getAttribute('style')).toContain('1080 / 1920');
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:00 / 2:00');
    s.intersect(false);
    s.intersect(true);
    s.visibility(false);
    s.visibility(true);
    s.window.dispatchEvent(new s.window.Event('pageshow'));
    expect(s.video.hasAttribute('src')).toBe(false);
    expect(s.play).not.toHaveBeenCalled();
    expect(s.poster).toHaveBeenCalledOnce();
  });

  it('keeps play usable when a poster is refused', async () => {
    const s = setup(0, 'https://example.com/clip.mp4', true, false, true);
    await Promise.resolve();
    await Promise.resolve();
    expect(s.video.hasAttribute('src')).toBe(false);
    expect(s.window.document.querySelector('.big-play')).not.toBeNull();
    expect(s.window.document.querySelector('.error')).toBeNull();
    s.window.document.querySelector<HTMLButtonElement>('#play')!.click();
    expect(s.video.src).toBe('https://example.com/clip.mp4#t=0.001');
    expect(s.play).toHaveBeenCalledOnce();
  });

  it('loads on scrub and seeks when metadata becomes seekable', () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    const scrub = s.window.document.querySelector<HTMLInputElement>('#scrub')!;
    scrub.max = '120';
    scrub.value = '35';
    scrub.dispatchEvent(new s.window.Event('input'));
    expect(s.video.hasAttribute('src')).toBe(true);
    s.video.currentTime = 0;
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    expect(s.video.currentTime).toBe(35);
    expect(s.play).not.toHaveBeenCalled();
  });

  it('scrubs loaded media without freezing the display on an unseekable target', () => {
    const s = setup();
    s.video.dispatchEvent(new s.window.Event('canplay'));
    Object.defineProperty(s.video, 'readyState', { get: () => 2 });
    Object.defineProperty(s.video, 'seekable', { value: { length: 0 } });
    const scrub = s.window.document.querySelector<HTMLInputElement>('#scrub')!;
    scrub.max = '120';
    scrub.value = '90';
    scrub.dispatchEvent(new s.window.Event('input'));
    expect(s.video.currentTime).toBe(90);
    s.video.currentTime = 91;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    expect(scrub.value).toBe('91');
  });

  function offerEveryFullScreen(s: ReturnType<typeof setup>) {
    const player = s.window.document.querySelector<HTMLElement>('#player')!;
    const standard = vi.fn().mockResolvedValue(undefined);
    const ofVideo = vi.fn().mockResolvedValue(undefined);
    const native = vi.fn();
    Object.defineProperty(s.window.document, 'fullscreenEnabled', { value: true });
    Object.defineProperty(player, 'requestFullscreen', { value: standard });
    Object.defineProperty(s.video, 'requestFullscreen', { value: ofVideo });
    Object.defineProperty(s.video, 'webkitEnterFullscreen', { value: native });
    const fullScreenAs = (element: Element | null) => {
      Object.defineProperty(s.window.document, 'fullscreenElement', { value: element, configurable: true });
      s.window.document.dispatchEvent(new s.window.Event('fullscreenchange'));
    };
    return { standard, ofVideo, native, enter: () => fullScreenAs(player), leave: () => fullScreenAs(null) };
  }

  const click = (s: ReturnType<typeof setup>, id: string) => s.window.document.querySelector<HTMLElement>(id)!.click();
  const playing = (s: ReturnType<typeof setup>) => Object.defineProperty(s.video, 'paused', { get: () => false });

  it('takes the player into full screen during the idle tap with playback frozen', () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    const full = offerEveryFullScreen(s);
    click(s, '#full');
    expect(full.standard).toHaveBeenCalledOnce();
    expect(full.ofVideo).not.toHaveBeenCalled();
    expect(full.native).not.toHaveBeenCalled();
    expect(s.play).toHaveBeenCalledOnce();
    expect(s.video.playbackRate).toBe(0);
    full.enter();
    expect(s.video.loop).toBe(true);
    expect(s.video.controls).toBe(false);
    full.leave();
    expect(s.pause).toHaveBeenCalledOnce();
    expect(s.video.playbackRate).toBe(1);
    expect(s.video.loop).toBe(false);
  });

  it('plays a frozen clip that something else paused on the first tap', () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    const full = offerEveryFullScreen(s);
    click(s, '#full');
    full.enter();
    expect(s.video.paused).toBe(true);
    click(s, '#stage');
    expect(s.video.playbackRate).toBe(1);
    expect(s.play).toHaveBeenCalledTimes(2);
  });

  it('freezes instead of pausing a loaded clip in full screen, never using the native player', () => {
    const s = setup();
    const full = offerEveryFullScreen(s);
    playing(s);
    click(s, '#full');
    expect(full.standard).toHaveBeenCalledOnce();
    expect(full.native).not.toHaveBeenCalled();
    full.enter();
    click(s, '#play');
    expect(s.pause).not.toHaveBeenCalled();
    expect(s.video.playbackRate).toBe(0);
    expect(s.window.document.querySelector('#play')!.getAttribute('aria-label')).toBe('Play');
    click(s, '#stage');
    expect(s.video.playbackRate).toBe(1);
    expect(s.window.document.querySelector('#play')!.getAttribute('aria-label')).toBe('Pause');
    s.intersect(false);
    expect(s.video.hasAttribute('src')).toBe(true);
  });

  it('freezes a full screen clip just before its end, and replays it from the start', () => {
    const s = setup();
    const full = offerEveryFullScreen(s);
    playing(s);
    click(s, '#full');
    full.enter();
    s.video.currentTime = 119.8;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    expect(s.video.playbackRate).toBe(0);
    click(s, '#play');
    expect(s.video.currentTime).toBe(0);
    expect(s.video.playbackRate).toBe(1);
  });

  it('leaves full screen from the full screen button', () => {
    const s = setup();
    const full = offerEveryFullScreen(s);
    const exit = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(s.window.document, 'exitFullscreen', { value: exit });
    click(s, '#full');
    full.enter();
    expect(s.window.document.querySelector('#full')!.getAttribute('aria-label')).toBe('Leave full screen');
    click(s, '#full');
    expect(exit).toHaveBeenCalledOnce();
    expect(full.standard).toHaveBeenCalledOnce();
  });

  it('waits for metadata for Safari full screen and falls back to native playback', () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    const full = vi.fn(() => { throw new Error('gesture required'); });
    Object.defineProperty(s.video, 'webkitEnterFullscreen', { value: full });
    s.window.document.querySelector<HTMLButtonElement>('#full')!.click();
    expect(s.video.hasAttribute('src')).toBe(true);
    expect(full).not.toHaveBeenCalled();
    expect(s.play).toHaveBeenCalledOnce();
    expect(s.video.hasAttribute('playsinline')).toBe(false);
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    expect(full).toHaveBeenCalledOnce();
    expect(s.video.hasAttribute('playsinline')).toBe(false);
    expect(s.play).toHaveBeenCalledOnce();
    s.video.dispatchEvent(new s.window.Event('webkitbeginfullscreen'));
    s.video.dispatchEvent(new s.window.Event('webkitendfullscreen'));
    expect(s.video.hasAttribute('playsinline')).toBe(true);
  });

  it('restores inline playback and reports a refused full screen fallback', async () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    Object.defineProperty(s.video, 'webkitEnterFullscreen', { value: () => { throw new Error('gesture'); } });
    s.play.mockRejectedValueOnce(new Error('play refused'));
    s.window.document.querySelector<HTMLButtonElement>('#full')!.click();
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    await Promise.resolve();
    expect(s.toast).toHaveBeenCalledWith(expect.stringContaining('play refused'), 'error');
    expect(s.video.hasAttribute('playsinline')).toBe(true);
  });

  it('reports a stalled full screen request and removes its metadata listener', () => {
    vi.useFakeTimers();
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    const full = vi.fn();
    Object.defineProperty(s.video, 'webkitEnterFullscreen', { value: full });
    s.window.document.querySelector<HTMLButtonElement>('#full')!.click();
    s.intersect(false);
    expect(s.video.hasAttribute('src')).toBe(true);
    vi.advanceTimersByTime(2001);
    expect(s.toast).toHaveBeenCalledOnce();
    expect(s.video.hasAttribute('src')).toBe(false);
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    expect(full).not.toHaveBeenCalled();
  });

  it('keeps the poster until a media frame arrives and brings it back on release', async () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    await Promise.resolve();
    const player = s.window.document.querySelector('#player')!;
    s.window.document.querySelector<HTMLButtonElement>('#play')!.click();
    expect(player.classList.contains('has-frame')).toBe(false);
    s.video.dispatchEvent(new s.window.Event('loadeddata'));
    expect(player.classList.contains('has-frame')).toBe(true);
    s.intersect(false);
    expect(player.classList.contains('has-frame')).toBe(false);
  });

  it('reports a play rejection after intent' , async () => {
    const s = setup(0, 'artifacts/sample.mp4', true, false);
    s.play.mockRejectedValueOnce(new Error('refused'));
    s.window.document.querySelector<HTMLButtonElement>('#play')!.click();
    await Promise.resolve();
    expect(s.window.document.querySelector('.error')!.textContent).toContain('refused');
  });

  it('shows the full duration when inline playback ends just shy of duration', () => {
    const s = setup();
    Object.defineProperty(s.video, 'duration', { get: () => 29.02, configurable: true });
    Object.defineProperty(s.video, 'paused', { get: () => false, configurable: true });
    s.video.dispatchEvent(new s.window.Event('play'));
    s.video.currentTime = 28.99;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:28 / 0:29');

    Object.defineProperty(s.video, 'ended', { get: () => true, configurable: true });
    s.video.dispatchEvent(new s.window.Event('ended'));

    const player = s.window.document.querySelector('#player')!;
    const scrub = s.window.document.querySelector<HTMLInputElement>('#scrub')!;
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:29 / 0:29');
    expect(scrub.style.getPropertyValue('--played')).toBe('1');
    expect(player.classList.contains('started')).toBe(false);
    expect(player.classList.contains('playing')).toBe(false);
  });

  it('shows the full duration on a full screen end-freeze and resets to replay on exit', () => {
    const s = setup();
    const full = offerEveryFullScreen(s);
    Object.defineProperty(s.video, 'duration', { get: () => 29.02, configurable: true });
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    let isPaused = false;
    Object.defineProperty(s.video, 'paused', { get: () => isPaused, configurable: true });
    s.pause.mockImplementation(() => { isPaused = true; });
    s.video.dispatchEvent(new s.window.Event('play'));
    click(s, '#full');
    full.enter();

    s.video.currentTime = 28.6;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));

    const player = s.window.document.querySelector('#player')!;
    const scrub = s.window.document.querySelector<HTMLInputElement>('#scrub')!;
    expect(s.video.playbackRate).toBe(0);
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:29 / 0:29');
    expect(scrub.style.getPropertyValue('--played')).toBe('1');

    full.leave();
    expect(player.classList.contains('started')).toBe(false);
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:29 / 0:29');
    expect(scrub.style.getPropertyValue('--played')).toBe('1');

    click(s, '#play');
    expect(s.video.currentTime).toBe(0);
  });

  it('replays from the start after release when a clip finished in full screen or inline', () => {
    const s = setup();
    const full = offerEveryFullScreen(s);
    Object.defineProperty(s.video, 'duration', { get: () => 29.02, configurable: true });
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    let isPaused = false;
    Object.defineProperty(s.video, 'paused', { get: () => isPaused, configurable: true });
    s.pause.mockImplementation(() => { isPaused = true; });
    click(s, '#full');
    full.enter();
    s.video.currentTime = 28.6;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    full.leave();

    s.intersect(false);
    s.intersect(true);
    s.intersect(false);
    s.intersect(true);
    expect(s.video.getAttribute('src')).toBe('/data/artifacts/sample.mp4#t=0.001');
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:29 / 0:29');

    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    s.video.dispatchEvent(new s.window.Event('play'));
    s.video.currentTime = 5;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    expect(s.window.document.querySelector('#time')!.textContent).toBe('0:05 / 0:29');
  });

  it('keeps the rewind target when playing a fragment clip before seekable', () => {
    const s = setup(2, 'artifacts/sample.mp4#t=30');
    Object.defineProperty(s.video, 'duration', { get: () => 29.02, configurable: true });
    Object.defineProperty(s.video, 'ended', { get: () => true, configurable: true });
    s.video.dispatchEvent(new s.window.Event('ended'));
    s.intersect(false);
    s.intersect(true);
    Object.defineProperty(s.video, 'seekable', { value: { length: 0 }, configurable: true });
    Object.defineProperty(s.video, 'readyState', { get: () => 1, configurable: true });
    s.video.currentTime = 30;
    s.video.dispatchEvent(new s.window.Event('loadedmetadata'));
    click(s, '#play');
    Object.defineProperty(s.video, 'seekable', { value: { length: 1, start: () => 0, end: () => 29.02 }, configurable: true });
    s.video.dispatchEvent(new s.window.Event('canplay'));
    expect(s.video.currentTime).toBe(0.001);
  });

  it('freezes clips shorter than 500 ms near their end in full screen', () => {
    const s = setup();
    const full = offerEveryFullScreen(s);
    Object.defineProperty(s.video, 'duration', { get: () => 0.4, configurable: true });
    playing(s);
    click(s, '#full');
    full.enter();

    s.video.currentTime = 0.05;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    expect(s.video.playbackRate).toBe(1);

    s.video.currentTime = 0.25;
    s.video.dispatchEvent(new s.window.Event('timeupdate'));
    expect(s.video.playbackRate).toBe(0);
  });
});

describe('built-in sound player', () => {
  it('shows the full duration when playback ends just shy of duration', () => {
    dom = new JSDOM(soundHtml, { runScripts: 'outside-only' });
    const { window } = dom;
    const audio = window.document.querySelector('audio')!;
    Object.defineProperties(audio, {
      duration: { get: () => 29.02, configurable: true },
      paused: { get: () => false, configurable: true },
      ended: { get: () => false, configurable: true },
      currentTime: { value: 28.99, writable: true, configurable: true },
    });
    Object.assign(window, {
      lucidos: {
        params: () => ({ clip: 'artifacts/sample.mp3' }),
        data: { url: (path: string) => '/data/' + path },
        ui: { applyPreferences() {}, watchPreferences() {} },
      },
    });
    const script = [...window.document.scripts].find(s => s.textContent?.includes('const audio'))!;
    window.eval(script.textContent!);
    audio.dispatchEvent(new window.Event('loadedmetadata'));
    audio.dispatchEvent(new window.Event('play'));
    audio.dispatchEvent(new window.Event('timeupdate'));
    expect(window.document.querySelector('#time')!.textContent).toBe('0:28 / 0:29');

    Object.defineProperty(audio, 'ended', { get: () => true, configurable: true });
    audio.dispatchEvent(new window.Event('ended'));

    const player = window.document.querySelector('#player')!;
    const scrub = window.document.querySelector<HTMLInputElement>('#scrub')!;
    expect(window.document.querySelector('#time')!.textContent).toBe('0:29 / 0:29');
    expect(scrub.style.getPropertyValue('--played')).toBe('1');
    expect(player.classList.contains('playing')).toBe(false);
    expect(window.document.querySelector('#play')!.getAttribute('aria-label')).toBe('Play');
  });
});
