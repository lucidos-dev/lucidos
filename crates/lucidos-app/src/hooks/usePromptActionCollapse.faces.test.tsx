// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { useRef } from 'preact/hooks';
import type { ComposerCompact } from './useComposerCompact';
import { FOLD_KEY_ATTR, leastWidthOf, usePromptActionCollapse } from './usePromptActionCollapse';

const KEYS = ['a', 'b'];
const GROUPS = ['row', 'row'] as const;
const DESKTOP_WIDTH = 40;
const COMPACT_WIDTH = 10;
const PINNED_WIDTH = 10;
const ROW_WIDTH = 70;

let host: HTMLDivElement;
let scale = 1;
const realRect = HTMLElement.prototype.getBoundingClientRect;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  scale = 1;
  Object.defineProperty(document, 'fonts', { configurable: true, value: new EventTarget() });
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => ROW_WIDTH });
  HTMLElement.prototype.getBoundingClientRect = function rect(this: HTMLElement) {
    const compact = this.closest('[data-composer-compact]') !== null;
    const width = this.hasAttribute(FOLD_KEY_ATTR) ? (compact ? COMPACT_WIDTH : DESKTOP_WIDTH) : PINNED_WIDTH;
    return { width: width * scale } as DOMRect;
  };
});

afterEach(() => {
  render(null, host);
  host.remove();
  vi.unstubAllGlobals();
  HTMLElement.prototype.getBoundingClientRect = realRect;
  Reflect.deleteProperty(HTMLElement.prototype, 'clientWidth');
  Reflect.deleteProperty(document, 'fonts');
  document.documentElement.removeAttribute('style');
});

function Row({ compact }: { compact: ComposerCompact }) {
  const ref = useRef<HTMLDivElement>(null);
  const folded = usePromptActionCollapse(ref, KEYS, GROUPS, compact);
  return (
    <div ref={ref} data-composer-compact={compact || undefined} data-folded={folded}>
      {KEYS.slice(folded).map((key) => <span key={key} data-row-item="fold" {...{ [FOLD_KEY_ATTR]: key }} />)}
      <button data-row-item />
    </div>
  );
}

const foldedCount = () => Number(host.querySelector('[data-folded]')!.getAttribute('data-folded'));

async function draw(compact: ComposerCompact) {
  await act(async () => {
    render(<Row compact={compact} />, host);
    await Promise.resolve();
  });
}

describe('the fold follows the face set', () => {
  it('unfolds when the compact faces fit, and folds again when the desktop ones return', async () => {
    await draw(null);
    expect(foldedCount()).toBe(2);
    await draw('all');
    expect(foldedCount()).toBe(0);
    await draw(null);
    expect(foldedCount()).toBe(2);
  });
});

describe('the fold follows the UI scale', () => {
  const setScale = async (next: number) => {
    await act(async () => {
      scale = next;
      document.documentElement.style.setProperty('--user-ui-scale', `${next * 100}%`);
      await new Promise((done) => setTimeout(done, 0));
      await new Promise((done) => requestAnimationFrame(() => done(null)));
    });
  };

  it('stands every icon again when the scale returns to one that has the room', async () => {
    await draw('all');
    expect(foldedCount()).toBe(0);
    await setScale(4);
    expect(foldedCount()).toBe(2);
    await setScale(1);
    expect(foldedCount()).toBe(0);
  });
});

describe('a member that can shrink counts at its floor', () => {
  const drawn = (style: string) => {
    const el = document.createElement('span');
    el.setAttribute(FOLD_KEY_ATTR, 'a');
    el.setAttribute('style', style);
    host.appendChild(el);
    return leastWidthOf(el);
  };

  it('takes the floor of a stretched member, and the drawn width of a rigid one', () => {
    expect(drawn('flex-shrink: 1; min-width: 24px')).toBe(24);
    expect(drawn('flex-shrink: 0; min-width: 24px')).toBe(DESKTOP_WIDTH);
    expect(drawn('flex-shrink: 1')).toBe(DESKTOP_WIDTH);
  });
});
