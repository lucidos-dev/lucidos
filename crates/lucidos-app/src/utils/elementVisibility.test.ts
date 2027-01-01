// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { isElementVisible, unmeasurableBox } from './elementVisibility';

afterEach(() => document.documentElement.querySelectorAll(':scope > div').forEach(node => node.remove()));

function box(parent: HTMLElement, width: number, height: number, display = 'block') {
  const element = document.createElement('div');
  element.style.display = display;
  parent.append(element);
  vi.spyOn(element, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, width, height));
  return element;
}

it('sees a measurable descendant through an ancestor that generates no box', () => {
  const pane = box(document.documentElement, 100, 100);
  const wrapper = box(pane, 0, 0, 'contents');
  const child = box(wrapper, 20, 10);
  expect(isElementVisible(child)).toBe(true);
});

it('returns the box to observe, even when the target itself still has dimensions', () => {
  const clipped = box(document.documentElement, 20, 0);
  const wrapper = box(clipped, 0, 0, 'contents');
  const child = box(wrapper, 20, 10);
  expect(unmeasurableBox(child)).toBe(clipped);
  expect(isElementVisible(child)).toBe(false);
  const collapsed = box(wrapper, 0, 0);
  expect(unmeasurableBox(collapsed)).toBe(collapsed);
});
