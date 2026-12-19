// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { BlobImage } from '../BlobImage';
import { retryDelayMs } from '../../../utils/imageRetry';

const host = document.createElement('div');

afterEach(() => {
  act(() => render(null, host));
  vi.useRealTimers();
});

it('retries a transiently broken blob preview without remounting it', async () => {
  vi.useFakeTimers();
  const src = '/api/v1/blobs/example/preview';
  act(() => render(<BlobImage src={src} />, host));
  const image = host.querySelector('img')!;
  expect(image.getAttribute('src')).toBe(src);
  act(() => { image.dispatchEvent(new Event('error')); });
  await act(async () => { await vi.advanceTimersByTimeAsync(retryDelayMs(0)); });
  expect(host.querySelector('img')).toBe(image);
  expect(image.getAttribute('src')).toBe(`${src}?retry=1`);
});
