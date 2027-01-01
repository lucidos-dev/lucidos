import { expect, it } from 'vitest';
import { captureWorkletUrl } from './captureWorklet';

it('keeps the worklet module fetchable at the same URL on subsequent calls', async () => {
  const first = captureWorkletUrl();
  const load = () => fetch(first).then((response) => response.text());
  const module = await load();
  expect(module).toContain('registerProcessor');
  expect(captureWorkletUrl()).toBe(first);
  expect(await load()).toBe(module);
});
