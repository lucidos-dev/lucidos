// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { useRef } from 'preact/hooks';
import { act } from 'preact/test-utils';
import { computeAnchorPosition, pointAnchor, useAnchoredPosition, type AnchorBox } from '../useAnchoredPopover';
import { installFocusedFieldVisible } from '../useFocusedFieldVisible';
import { useHideOnScroll } from '../useHideOnScroll';
import { mobileView, preferences } from '../../store/store';
import { viewportIsMobile } from '../../utils/viewport';
import { nativeKeyboardMoving } from '../../utils/dom';
import { resetNativeKeyboardForTest, takeOverKeyboard } from '../../utils/nativeKeyboard';
import { installFakeIosShell, keyboardChanged, type FakeIosShell } from '../../utils/__tests__/fakeIosShell';

vi.mock('../../utils/clientLog', () => ({ postClientLog: vi.fn() }));

const SCREEN_PX = 874;
const KEYS_PX = 336;
const MISREAD_PX = 200;

let shell: FakeIosShell;
let viewport: EventTarget & { height: number; offsetTop: number };
let host: HTMLElement;

function misreadViewport(height = MISREAD_PX) {
  viewport.height = height;
  viewport.dispatchEvent(new Event('resize'));
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 60));

beforeEach(() => {
  viewport = Object.assign(new EventTarget(), { height: SCREEN_PX, offsetTop: 0 });
  Object.defineProperty(window, 'visualViewport', { value: viewport, configurable: true });
  Object.defineProperty(window, 'innerHeight', { value: SCREEN_PX, configurable: true });
  Object.defineProperty(window, 'innerWidth', { value: 402, configurable: true });
  shell = installFakeIosShell();
  takeOverKeyboard();
  host = document.createElement('div');
  document.body.appendChild(host);
});

afterEach(() => {
  render(null, host);
  resetNativeKeyboardForTest();
  shell.remove();
  document.body.innerHTML = '';
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('an anchored popover in the shell', () => {
  const lowAnchor = pointAnchor({ x: 20, y: 600 });

  it('fits above the native keys, whatever the viewport says', () => {
    shell.send(keyboardChanged(KEYS_PX));
    for (const misread of [SCREEN_PX, MISREAD_PX, 0]) {
      misreadViewport(misread);
      expect(computeAnchorPosition(lowAnchor, 200, 100).placement).toBe('top-start');
    }
  });

  it('uses the whole page once the native keys are down', () => {
    shell.send(keyboardChanged(0));
    misreadViewport();
    expect(computeAnchorPosition(lowAnchor, 200, 100).placement).toBe('bottom-start');
  });

  it('measures again when the keys move and when the page has landed', async () => {
    let anchorTop = 600;
    const anchor: AnchorBox = { getBoundingClientRect: () => pointAnchor({ x: 20, y: anchorTop }).getBoundingClientRect() };
    function Panel() {
      const ref = useRef<HTMLDivElement>(null);
      const pos = useAnchoredPosition(anchor, ref);
      return <div ref={ref} data-top={pos?.top} />;
    }
    const drawnTop = () => Number(host.querySelector('[data-top]')!.getAttribute('data-top'));
    await act(async () => render(<Panel />, host));
    const before = drawnTop();

    nativeKeyboardMoving.value = true;
    await act(async () => { shell.send(keyboardChanged(KEYS_PX, 250)); await settle(); });
    expect(drawnTop()).toBeLessThan(before);

    anchorTop = 300;
    await act(async () => { nativeKeyboardMoving.value = false; await settle(); });
    expect(drawnTop()).toBeGreaterThan(anchorTop);
    expect(drawnTop()).toBeLessThan(anchorTop + 20);
  });
});

describe('the focused-field reveal in the shell', () => {
  const VIEW_PX = 600;
  const FIELD_PX = 40;
  let stop: () => void;
  let frames: FrameRequestCallback[];
  let clock: number;

  const flush = () => { for (const frame of frames.splice(0)) frame(0); };
  const outliveSettle = () => { clock += 10_000; flush(); };

  function mountField(fieldTop: number) {
    host.innerHTML = '<div style="overflow-y: auto"><input type="text"></div>';
    const pane = host.firstElementChild as HTMLElement;
    const field = host.querySelector('input')!;
    let scrollTop = 0;
    Object.defineProperties(pane, {
      scrollTop: { get: () => scrollTop, set: (top: number) => { scrollTop = top; } },
      scrollHeight: { value: 3000 },
      clientHeight: { value: VIEW_PX },
    });
    pane.getBoundingClientRect = () => ({ top: 0, bottom: VIEW_PX }) as DOMRect;
    const at = { top: fieldTop };
    field.getBoundingClientRect = () => ({ top: at.top - scrollTop, bottom: at.top - scrollTop + FIELD_PX }) as DOMRect;
    return { pane, field, at };
  }

  beforeEach(() => {
    frames = [];
    clock = 0;
    vi.spyOn(performance, 'now').mockImplementation(() => clock);
    vi.stubGlobal('requestAnimationFrame', (frame: FrameRequestCallback) => frames.push(frame));
    vi.stubGlobal('cancelAnimationFrame', () => { frames = []; });
    stop = installFocusedFieldVisible();
  });

  afterEach(() => stop());

  it('ignores a viewport resize and settles on the native keys', () => {
    const { pane, field, at } = mountField(300);
    shell.send(keyboardChanged(0));
    field.focus();
    outliveSettle();
    at.top = 1000;
    misreadViewport();
    flush();
    expect(pane.scrollTop).toBe(0);

    shell.send(keyboardChanged(KEYS_PX, 250));
    flush();
    expect(pane.scrollTop).toBe(1000 + FIELD_PX + 16 - VIEW_PX);
  });

  it('settles again when the page has landed', () => {
    const { pane, field, at } = mountField(300);
    nativeKeyboardMoving.value = true;
    shell.send(keyboardChanged(KEYS_PX, 250));
    field.focus();
    outliveSettle();
    at.top = 1000;
    nativeKeyboardMoving.value = false;
    flush();
    expect(pane.scrollTop).toBeGreaterThan(0);
  });
});

describe('the header in the shell', () => {
  function Header() {
    const ref = useRef<HTMLElement>(null);
    useHideOnScroll(ref);
    return <header class="app-header" ref={ref} />;
  }

  const headerIsAway = () => host.querySelector<HTMLElement>('.app-header')!.style.translate !== '';
  let field: HTMLTextAreaElement;

  beforeEach(async () => {
    vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
      const height = this.classList.contains('app-header') ? 100 : 0;
      return { top: 0, left: 0, right: 0, bottom: height, width: 0, height, x: 0, y: 0, toJSON() {} } as DOMRect;
    });
    preferences.value = { status: 'loaded', data: { mobile_dynamic_bars: 'true' } };
    mobileView.value = 'thread';
    viewportIsMobile.value = true;
    const wrapper = document.createElement('div');
    wrapper.className = 'mobile-swipe-wrapper';
    wrapper.innerHTML = `
      <div class="mobile-swipe-pane"><div class="thread-content visible"></div>
        <div class="prompt-area"><textarea></textarea></div></div>`;
    document.body.appendChild(wrapper);
    field = wrapper.querySelector('textarea')!;
    shell.send(keyboardChanged(0));
    await act(async () => { render(<Header />, host); await settle(); });
  });

  afterEach(() => { preferences.value = { status: 'not-loaded' }; });

  it('goes away with the native keys, not with focus or a viewport reading', async () => {
    field.focus();
    misreadViewport();
    await settle();
    expect(headerIsAway()).toBe(false);

    shell.send(keyboardChanged(KEYS_PX, 250));
    await settle();
    expect(headerIsAway()).toBe(true);
  });

  it('comes back when the native keys close, though the field keeps focus', async () => {
    field.focus();
    shell.send(keyboardChanged(KEYS_PX, 250));
    misreadViewport(SCREEN_PX);
    await settle();
    expect(headerIsAway()).toBe(true);

    shell.send(keyboardChanged(0, 250));
    await settle();
    expect(document.activeElement).toBe(field);
    expect(headerIsAway()).toBe(false);
  });

  it('goes away at once for a second field while the keys stay up', async () => {
    shell.send(keyboardChanged(KEYS_PX, 250));
    await settle();
    expect(headerIsAway()).toBe(false);
    field.focus();
    await settle();
    expect(headerIsAway()).toBe(true);
  });
});
