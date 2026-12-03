// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { ImageFrame } from '../ImageFrame';
import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from '../../../utils/loadingTiming';
import { MAX_ATTEMPTS, retryDelayMs } from '../../../utils/imageRetry';

const host = document.createElement('div');

afterEach(() => {
  act(() => render(null, host));
  vi.useRealTimers();
});

describe('ImageFrame', () => {
  it('settles immediately with no skeleton for an already-cached image', async () => {
    vi.useFakeTimers();
    const widthDesc = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, 'naturalWidth');
    const completeDesc = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, 'complete');
    Object.defineProperty(HTMLImageElement.prototype, 'naturalWidth', {
      configurable: true,
      get: () => 640,
    });
    Object.defineProperty(HTMLImageElement.prototype, 'complete', {
      configurable: true,
      get: () => true,
    });
    try {
      act(() => render(<ImageFrame src="/api/v1/blobs/cached/preview" alt="cached" />, host));
      const frame = host.querySelector('.image-loading-frame')!;
      expect(frame.getAttribute('data-image-state')).toBe('loaded');
      expect(host.querySelector('.image-loading-skeleton')).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS + 50); });
      expect(host.querySelector('.image-loading-skeleton')).toBeNull();
    } finally {
      if (widthDesc) Object.defineProperty(HTMLImageElement.prototype, 'naturalWidth', widthDesc);
      if (completeDesc) Object.defineProperty(HTMLImageElement.prototype, 'complete', completeDesc);
    }
  });

  it('never flashes a skeleton when the image loads before SPINNER_DELAY_MS', async () => {
    vi.useFakeTimers();
    act(() => render(<ImageFrame src="/api/v1/blobs/fast/preview" alt="fast" />, host));
    expect(host.querySelector('.image-loading-skeleton')).toBeNull();

    await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS - 10); });
    const img = host.querySelector('img')!;
    act(() => { img.dispatchEvent(new Event('load')); });

    await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS + 50); });
    expect(host.querySelector('.image-loading-skeleton')).toBeNull();
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('loaded');
  });

  it('shows the delayed shimmer skeleton on slow loads and clears it after LOADER_MIN_VISIBLE_MS', async () => {
    vi.useFakeTimers();
    act(() => render(<ImageFrame src="/api/v1/blobs/slow/preview" alt="slow" />, host));
    expect(host.querySelector('.image-loading-skeleton')).toBeNull();

    await act(async () => { await vi.advanceTimersByTimeAsync(SPINNER_DELAY_MS); });
    const skeleton = host.querySelector('.image-loading-skeleton');
    expect(skeleton).not.toBeNull();
    expect(skeleton!.querySelector('.sk-bar')).not.toBeNull();
    expect(skeleton!.querySelector('.image-loading-icon')).not.toBeNull();

    const img = host.querySelector('img')!;
    act(() => { img.dispatchEvent(new Event('load')); });

    await act(async () => { await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS); });
    expect(host.querySelector('.image-loading-skeleton')).toBeNull();
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('loaded');
  });

  it('retries transient errors without remounting img and recovers on load', async () => {
    vi.useFakeTimers();
    const onTerminalError = vi.fn();
    const src = '/api/v1/blobs/flaky/preview';
    act(() => render(<ImageFrame src={src} alt="flaky" onTerminalError={onTerminalError} />, host));
    const img = host.querySelector('img')!;

    act(() => { img.dispatchEvent(new Event('error')); });
    expect(onTerminalError).not.toHaveBeenCalled();
    expect(host.querySelector('.image-loading-failed')).toBeNull();

    await act(async () => { await vi.advanceTimersByTimeAsync(retryDelayMs(0)); });
    expect(host.querySelector('img')).toBe(img);
    expect(img.getAttribute('src')).toBe(`${src}?retry=1`);

    act(() => { img.dispatchEvent(new Event('load')); });
    await act(async () => { await vi.advanceTimersByTimeAsync(LOADER_MIN_VISIBLE_MS); });
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('loaded');
    expect(onTerminalError).not.toHaveBeenCalled();
  });

  it('shows the error fallback after retries exhaust and supports manual retry', async () => {
    vi.useFakeTimers();
    const onTerminalError = vi.fn();
    const src = '/api/v1/blobs/broken/preview';
    act(() => render(<ImageFrame src={src} alt="broken" onTerminalError={onTerminalError} />, host));
    const img = host.querySelector('img')!;

    for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt++) {
      act(() => { img.dispatchEvent(new Event('error')); });
      expect(host.querySelector('.image-loading-failed')).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(retryDelayMs(attempt)); });
    }

    act(() => { img.dispatchEvent(new Event('error')); });
    expect(onTerminalError).toHaveBeenCalledTimes(1);
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('failed');
    expect(host.querySelector('.image-loading-skeleton')).toBeNull();

    const retryBtn = host.querySelector<HTMLButtonElement>('.image-loading-retry')!;
    expect(retryBtn).not.toBeNull();
    act(() => { retryBtn.click(); });

    expect(host.querySelector('.image-loading-failed')).toBeNull();
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('loading');
    expect(img.getAttribute('src')).toBe(`${src}?retry=${MAX_ATTEMPTS + 1}`);

    act(() => { img.dispatchEvent(new Event('load')); });
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('loaded');
  });

  it('renders a compact retry control without text when compact is set', () => {
    const onTerminalError = vi.fn();
    act(() => render(<ImageFrame src="blob:https://example.test/abc" compact onTerminalError={onTerminalError} />, host));
    const img = host.querySelector('img')!;
    act(() => { img.dispatchEvent(new Event('error')); });

    expect(onTerminalError).toHaveBeenCalledTimes(1);
    expect(host.querySelector('.image-loading-failed-compact')).not.toBeNull();
    expect(host.querySelector('.image-loading-failed-label')).toBeNull();
    expect(host.querySelector('.image-loading-retry-compact')?.getAttribute('aria-label')).toBe('Retry image');
  });

  it('resets retry index and enters loading when src changes in place', async () => {
    vi.useFakeTimers();
    const first = '/api/v1/blobs/first/preview';
    const second = '/api/v1/blobs/second/preview';
    act(() => render(<ImageFrame src={first} alt="first" />, host));
    const img = host.querySelector('img')!;

    act(() => { img.dispatchEvent(new Event('error')); });
    await act(async () => { await vi.advanceTimersByTimeAsync(retryDelayMs(0)); });
    expect(img.getAttribute('src')).toBe(`${first}?retry=1`);

    Object.defineProperty(img, 'complete', { value: true, configurable: true });
    Object.defineProperty(img, 'naturalWidth', { value: 640, configurable: true });
    act(() => { img.dispatchEvent(new Event('load')); });

    act(() => render(<ImageFrame src={second} alt="second" />, host));
    expect(img.getAttribute('src')).toBe(second);
    expect(host.querySelector('.image-loading-frame')!.getAttribute('data-image-state')).toBe('loading');
  });
});
