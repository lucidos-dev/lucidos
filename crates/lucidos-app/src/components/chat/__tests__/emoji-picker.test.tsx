// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { EmojiPicker } from '../EmojiPicker';
import { EMOJI, EMOJI_SECTIONS, FAVOURITES } from '../emojiSearch';

let host: HTMLDivElement;
let anchor: HTMLButtonElement;
const close = vi.fn();
const choose = vi.fn(async (_emoji: string) => true);

beforeEach(() => {
  localStorage.clear();
  host = document.createElement('div');
  anchor = document.createElement('button');
  document.body.append(host, anchor);
  Element.prototype.scrollTo = vi.fn() as never;
  act(() => render(<EmojiPicker anchor={anchor} close={close} choose={choose} />, host));
});

afterEach(() => {
  render(null, host);
  host.remove();
  anchor.remove();
  vi.clearAllMocks();
});

const dialog = () => document.querySelector<HTMLElement>('[role=dialog][aria-label="Add reaction"]')!;
const input = () => dialog().querySelector('input')!;
const cells = () => [...dialog().querySelectorAll<HTMLButtonElement>('.emoji-grid button')];

function type(query: string) {
  act(() => {
    input().value = query;
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function press(key: string, init: KeyboardEventInit = {}) {
  act(() => { input().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init })); });
}

it('opens on the favourites, then draws every emoji under its section', () => {
  expect(cells().slice(0, FAVOURITES.length).map(b => b.textContent)).toEqual(FAVOURITES);
  expect(cells()).toHaveLength(FAVOURITES.length + EMOJI.length);
  const titles = [...dialog().querySelectorAll('.emoji-section-title')].map(el => el.textContent);
  expect(titles).toEqual(['Frequently used', ...EMOJI_SECTIONS.map(s => s.title)]);
});

it('does not track grid glyphs for repositioning as they scroll into view', () => {
  const observed: Element[] = [];
  vi.stubGlobal('IntersectionObserver', class {
    observe(target: Element) { observed.push(target); }
    unobserve() {}
    disconnect() {}
  });
  try {
    type('tada');
    type('');
    expect(observed.filter(el => el.closest('.emoji-grid'))).toHaveLength(0);
  } finally {
    vi.unstubAllGlobals();
  }
});

it('jumps straight to the last section, where an emoji can be picked', async () => {
  const last = EMOJI_SECTIONS[EMOJI_SECTIONS.length - 1];
  const sections = [...dialog().querySelectorAll<HTMLElement>('.emoji-section')];
  const target = sections[sections.length - 1];
  Object.defineProperty(target, 'offsetTop', { value: 9000 });
  act(() => dialog().querySelector<HTMLButtonElement>(`.emoji-foot [aria-label="${last.title}"]`)!.click());
  expect(Element.prototype.scrollTo).toHaveBeenCalledWith({ top: 9000, behavior: 'instant' });
  const cell = [...target.querySelectorAll('button')].pop()!;
  await act(async () => cell.click());
  expect(close).toHaveBeenCalled();
  expect(choose).toHaveBeenCalledWith(last.emoji[last.emoji.length - 1].emoji);
});

it('lights no section once a cleared search returns to the top', () => {
  const lit = () => dialog().querySelector('.emoji-foot [aria-current]');
  const scroller = dialog().querySelector<HTMLElement>('.emoji-scroll')!;
  act(() => { scroller.dispatchEvent(new Event('scroll')); });
  expect(lit()).not.toBeNull();
  type('tada');
  type('');
  expect(lit()).toBeNull();
});

it('puts the best match first, names it, and picks it on Enter', async () => {
  type('tada');
  expect(cells()[0].textContent).toBe('🎉');
  expect(cells()[0].classList).toContain('is-best');
  expect(dialog().querySelector('.emoji-foot')?.textContent).toContain(':tada:');
  press('Enter');
  await vi.waitFor(() => expect(choose).toHaveBeenCalledWith('🎉'));
  expect(JSON.parse(localStorage.getItem('lucidos.reaction-frequency')!)).toEqual({ '🎉': 1 });
});

it('picks nothing on Enter while an input method composes, before a search, or without a match', () => {
  press('Enter');
  type('tada');
  press('Enter', { isComposing: true });
  press('Enter', { keyCode: 229 });
  type('qqqqqqqq');
  expect(dialog().textContent).toContain('No emoji matches');
  press('Enter');
  expect(choose).not.toHaveBeenCalled();
});

it('closes from the hidden button without reacting', () => {
  const way = [...dialog().querySelectorAll('button')].find(b => b.textContent === 'Close emoji picker')!;
  act(() => way.click());
  expect(close).toHaveBeenCalled();
  expect(choose).not.toHaveBeenCalled();
});

it('closes on a press outside without reacting', () => {
  const outside = document.createElement('p');
  document.body.append(outside);
  act(() => {
    for (const kind of ['pointerdown', 'mousedown', 'click']) outside.dispatchEvent(new MouseEvent(kind, { bubbles: true }));
  });
  outside.remove();
  expect(close).toHaveBeenCalled();
  expect(choose).not.toHaveBeenCalled();
});
