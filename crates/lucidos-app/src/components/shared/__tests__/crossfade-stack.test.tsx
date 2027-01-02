// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { render } from 'preact';
import { CrossfadeStack } from '../CrossfadeStack';

const host = document.createElement('div');

afterEach(() => render(null, host));

it('switches which layer is visible without remounting either layer', () => {
  const layers = [{ key: 'short', node: 'Short' }, { key: 'long', node: 'A longer label' }];
  render(<CrossfadeStack layers={layers} current="short" />, host);
  const initialLayers = host.querySelectorAll('.crossfade-layer');
  expect(initialLayers).toHaveLength(2);
  const [short, long] = initialLayers;
  expect(host.querySelector('[data-current]')).toBe(short);
  expect(long.getAttribute('aria-hidden')).toBe('true');

  render(<CrossfadeStack layers={layers} current="long" />, host);
  const swappedLayers = host.querySelectorAll('.crossfade-layer');
  expect(swappedLayers).toHaveLength(2);
  expect(swappedLayers[0]).toBe(short);
  expect(swappedLayers[1]).toBe(long);
  expect(host.querySelector('[data-current]')).toBe(long);
  expect(long.hasAttribute('aria-hidden')).toBe(false);
  expect(short.getAttribute('aria-hidden')).toBe('true');
});
