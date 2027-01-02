// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const platformMock = vi.hoisted(() => ({ isWebKit: vi.fn(() => true) }));
const repaintMock = vi.hoisted(() => ({
  forceWebKitRepaint: vi.fn(),
}));

vi.mock('./platform', () => platformMock);
vi.mock('./webkitRepaint', async () => {
  const actual = await vi.importActual<typeof import('./webkitRepaint')>('./webkitRepaint');
  return {
    ...actual,
    forceWebKitRepaint: repaintMock.forceWebKitRepaint,
  };
});

import { installMarkdownImageRepaint } from './markdownImageRepaint';

function mountMarkdownImage(opts: { hostClass?: string; inWrapper?: boolean } = {}) {
  const host = document.createElement('div');
  if (opts.hostClass) host.className = opts.hostClass;
  const img = document.createElement('img');
  img.src = '/data/artifacts/preview.png';
  let wrapper: HTMLElement | null = null;
  if (opts.inWrapper !== false) {
    wrapper = document.createElement('span');
    wrapper.className = 'image-scroll-wrapper';
    wrapper.append(img);
    host.append(wrapper);
  } else {
    host.append(img);
  }
  document.body.append(host);
  return { host, wrapper, img };
}

describe('installMarkdownImageRepaint', () => {
  let stop: (() => void) | null = null;

  beforeEach(() => {
    vi.useFakeTimers();
    platformMock.isWebKit.mockReturnValue(true);
    repaintMock.forceWebKitRepaint.mockReset();
    document.body.innerHTML = '';
  });

  afterEach(() => {
    stop?.();
    stop = null;
    vi.useRealTimers();
    document.body.innerHTML = '';
  });

  it('is a no-op outside WebKit', () => {
    platformMock.isWebKit.mockReturnValue(false);
    stop = installMarkdownImageRepaint();
    const { img } = mountMarkdownImage({ hostClass: 'thread-content' });
    img.dispatchEvent(new Event('load'));
    expect(repaintMock.forceWebKitRepaint).not.toHaveBeenCalled();
  });

  it('repaints the image wrapper and enclosing scroll host after decode settles', async () => {
    stop = installMarkdownImageRepaint();
    const { host, wrapper, img } = mountMarkdownImage({ hostClass: 'thread-content' });
    let resolveDecode!: () => void;
    img.decode = vi.fn(() => new Promise<void>((r) => { resolveDecode = r; }));

    img.dispatchEvent(new Event('load'));
    expect(repaintMock.forceWebKitRepaint).not.toHaveBeenCalled();

    resolveDecode();
    await Promise.resolve();
    await Promise.resolve();

    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(wrapper);
    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(host);
  });

  it('still repaints when img.decode rejects', async () => {
    stop = installMarkdownImageRepaint();
    const { host, wrapper, img } = mountMarkdownImage({ hostClass: 'content-pane-body' });
    img.decode = vi.fn(() => Promise.reject(new Error('decode unsupported')));

    img.dispatchEvent(new Event('load'));
    await Promise.resolve();
    await Promise.resolve();

    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(wrapper);
    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(host);
  });

  it('ignores images outside preview containers', async () => {
    stop = installMarkdownImageRepaint();
    const { img } = mountMarkdownImage({ hostClass: 'thread-content', inWrapper: false });
    img.dispatchEvent(new Event('load'));
    await Promise.resolve();
    expect(repaintMock.forceWebKitRepaint).not.toHaveBeenCalled();
  });

  it('repaints plugin screenshots, their horizontal strip, and enclosing content pane', async () => {
    stop = installMarkdownImageRepaint();
    const pane = document.createElement('div');
    pane.className = 'content-pane-body';
    const strip = document.createElement('ul');
    strip.className = 'plugin-detail-strip';
    const shot = document.createElement('button');
    shot.className = 'plugin-detail-shot';
    const img = document.createElement('img');
    shot.append(img);
    strip.append(shot);
    pane.append(strip);
    document.body.append(pane);

    img.dispatchEvent(new Event('load'));
    await Promise.resolve();

    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(shot);
    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(strip);
    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(pane);
  });

  it('repaints image-loading-frame, image-popup-slide, and thumbnail containers without touching image-popup-strip', async () => {
    stop = installMarkdownImageRepaint();
    for (const [hostClass, wrapperClass, expectsHostRepaint] of [
      ['content-pane-body', 'image-loading-frame', true],
      ['image-popup-strip', 'image-popup-slide', false],
      ['thread-content', 'user-images', true],
      ['thread-content', 'image-preview-item', true],
    ] as const) {
      repaintMock.forceWebKitRepaint.mockReset();
      const host = document.createElement('div');
      host.className = hostClass;
      const wrapper = document.createElement('div');
      wrapper.className = wrapperClass;
      const img = document.createElement('img');
      wrapper.append(img);
      host.append(wrapper);
      document.body.append(host);

      img.dispatchEvent(new Event('load'));
      await Promise.resolve();

      expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(wrapper);
      if (expectsHostRepaint) {
        expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(host);
      } else {
        expect(repaintMock.forceWebKitRepaint).not.toHaveBeenCalledWith(host);
      }
    }
  });

  it('coalesces rapid image loads in the same scroll host', async () => {
    stop = installMarkdownImageRepaint();
    const host = document.createElement('div');
    host.className = 'thread-content';
    const w1 = document.createElement('span');
    w1.className = 'image-scroll-wrapper';
    const i1 = document.createElement('img');
    w1.append(i1);
    const w2 = document.createElement('span');
    w2.className = 'image-scroll-wrapper';
    const i2 = document.createElement('img');
    w2.append(i2);
    host.append(w1, w2);
    document.body.append(host);

    i1.dispatchEvent(new Event('load'));
    i2.dispatchEvent(new Event('load'));
    await Promise.resolve();

    const hostCallsBefore = repaintMock.forceWebKitRepaint.mock.calls.filter(([el]) => el === host);
    expect(hostCallsBefore).toHaveLength(1);
    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(w1);
    expect(repaintMock.forceWebKitRepaint).toHaveBeenCalledWith(w2);

    vi.advanceTimersByTime(300);
    const hostCallsAfter = repaintMock.forceWebKitRepaint.mock.calls.filter(([el]) => el === host);
    expect(hostCallsAfter).toHaveLength(2);
  });

  it('stops listening and cancels pending trailing repaints on dispose', async () => {
    stop = installMarkdownImageRepaint();
    const { host, img } = mountMarkdownImage({ hostClass: 'thread-content' });
    img.dispatchEvent(new Event('load'));
    img.dispatchEvent(new Event('load'));
    await Promise.resolve();
    repaintMock.forceWebKitRepaint.mockClear();

    stop();
    stop = null;
    vi.advanceTimersByTime(500);
    img.dispatchEvent(new Event('load'));
    await Promise.resolve();

    expect(repaintMock.forceWebKitRepaint).not.toHaveBeenCalled();
    expect(host.isConnected).toBe(true);
  });
});
