// @vitest-environment jsdom

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { IMAGE_LOADING_ATTR, installMarkdownImageLoading } from './markdownImageLoading';
import { IMAGE_RETRYING_ATTR } from './markdownImageRetry';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from './loadingTiming';

let stop: () => void;

function mountPendingImage(src = '/dev/data/artifacts/shot.png'): { wrapper: HTMLElement; img: HTMLImageElement } {
  const host = document.createElement('div');
  host.className = 'markdown-content';
  const wrapper = document.createElement('span');
  wrapper.className = 'image-scroll-wrapper';
  const img = document.createElement('img');
  img.setAttribute('src', src);
  Object.defineProperty(img, 'complete', { value: false, configurable: true });
  Object.defineProperty(img, 'naturalWidth', { value: 0, configurable: true });
  wrapper.append(img);
  host.append(wrapper);
  document.body.append(host);
  return { wrapper, img };
}

beforeEach(() => {
  vi.useFakeTimers();
  document.body.innerHTML = '';
  stop = installMarkdownImageLoading();
});

afterEach(() => {
  stop();
  vi.useRealTimers();
  document.body.innerHTML = '';
});

describe('installMarkdownImageLoading', () => {
  it('sets data-image-loading only after SPINNER_DELAY_MS and holds it for LOADER_MIN_VISIBLE_MS', async () => {
    const { wrapper, img } = mountPendingImage();
    await Promise.resolve();
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(false);

    vi.advanceTimersByTime(SPINNER_DELAY_MS - 1);
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(false);

    vi.advanceTimersByTime(1);
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(true);

    img.dispatchEvent(new Event('load'));
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(true);

    vi.advanceTimersByTime(LOADER_MIN_VISIBLE_MS - 1);
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(true);

    vi.advanceTimersByTime(1);
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(false);
  });

  it('never marks an already-cached image as loading', async () => {
    const host = document.createElement('div');
    const wrapper = document.createElement('span');
    wrapper.className = 'image-scroll-wrapper';
    const img = document.createElement('img');
    img.setAttribute('src', '/dev/data/artifacts/cached.png');
    Object.defineProperty(img, 'complete', { value: true, configurable: true });
    Object.defineProperty(img, 'naturalWidth', { value: 640, configurable: true });
    wrapper.append(img);
    host.append(wrapper);
    document.body.append(host);

    await Promise.resolve();
    vi.advanceTimersByTime(SPINNER_DELAY_MS * 2);
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(false);
  });

  it('keeps the loading state while retrying and clears it on terminal error', async () => {
    const { wrapper, img } = mountPendingImage();
    await Promise.resolve();
    vi.advanceTimersByTime(SPINNER_DELAY_MS);
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(true);

    img.setAttribute(IMAGE_RETRYING_ATTR, '');
    img.dispatchEvent(new Event('error'));
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(true);

    img.removeAttribute(IMAGE_RETRYING_ATTR);
    img.dispatchEvent(new Event('error'));
    expect(wrapper.hasAttribute(IMAGE_LOADING_ATTR)).toBe(false);
  });
});
