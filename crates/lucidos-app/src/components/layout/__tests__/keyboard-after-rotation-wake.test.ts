// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { trackAppHeight, trackKeyboardFocus, KEYBOARD_RISE_GRACE_MS } from '../MobileSwipeContainer';
import { resetKeyboardCloseState } from '../keyboardCloseRelayout';
import { toasts } from '../../../store/store';

const platform = vi.hoisted(() => ({ ios: true }));
vi.mock('../../../utils/platform', async (importOriginal) => ({
  ...await importOriginal<typeof import('../../../utils/platform')>(),
  isIOS: () => platform.ios,
}));

const SCREEN = { width: 402, height: 874 };
const KEYS_UP = 478;
const BLIND_NOTICE_KEY = 'ios-blind-viewport';

let viewport: EventTarget & { height: number; offsetTop: number };
let teardowns: (() => void)[] = [];

const appHeight = () => document.documentElement.style.getPropertyValue('--app-height');
const setLayout = (width: number, height: number) => {
  Object.defineProperty(window, 'innerWidth', { value: width, configurable: true });
  Object.defineProperty(window, 'innerHeight', { value: height, configurable: true });
};
const resizeViewport = (height: number) => {
  viewport.height = height;
  viewport.dispatchEvent(new Event('resize'));
};
const wake = () => document.dispatchEvent(new Event('visibilitychange'));
const mountField = () => {
  const field = document.createElement('textarea');
  document.body.appendChild(field);
  return field;
};
const healthyKeyboardCycle = (field: HTMLTextAreaElement) => {
  field.focus();
  resizeViewport(KEYS_UP);
  field.blur();
  resizeViewport(SCREEN.height);
};
const wakeThroughSquareReading = (side = SCREEN.width, vvHeight = side) => {
  setLayout(side, side);
  viewport.height = vvHeight;
  wake();
  setLayout(SCREEN.width, SCREEN.height);
  viewport.height = SCREEN.height;
  window.dispatchEvent(new Event('resize'));
};

describe('the keyboard after a wake that reads a square viewport', () => {
  beforeEach(() => {
    platform.ios = true;
    vi.stubGlobal('scrollTo', () => {});
    vi.stubGlobal('screen', SCREEN);
    localStorage.clear();
    toasts.value = [];
    viewport = Object.assign(new EventTarget(), { height: SCREEN.height, offsetTop: 0 });
    Object.defineProperty(window, 'visualViewport', { value: viewport, configurable: true });
    setLayout(SCREEN.width, SCREEN.height);
    teardowns = [trackAppHeight()!, trackKeyboardFocus()];
  });

  afterEach(() => {
    for (const teardown of teardowns) teardown();
    resetKeyboardCloseState();
    toasts.value = [];
    document.body.innerHTML = '';
    localStorage.clear();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('keeps the composer above the keys on every open, though iOS reports no keyboard', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();
    expect(appHeight()).toBe(`${SCREEN.height}px`);

    field.value = 'half a thought';
    for (let open = 1; open <= 3; open += 1) {
      field.focus();
      expect(appHeight(), `open ${open}`).toBe(`${KEYS_UP}px`);
      field.blur();
      expect(appHeight(), `close ${open}`).toBe(`${SCREEN.height}px`);
    }
    expect(field.value).toBe('half a thought');
  });

  it('answers a square reading on the long side too, from a turn the other way', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading(SCREEN.height);

    field.focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('arms when the square wake also reads a zero visual viewport', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading(SCREEN.width, 0);

    field.focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('takes no keyboard from a visual viewport that lags the corrected layout', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    setLayout(SCREEN.width, SCREEN.width);
    viewport.height = SCREEN.width;
    wake();
    setLayout(SCREEN.width, SCREEN.height);
    window.dispatchEvent(new Event('resize'));
    resizeViewport(SCREEN.height);

    field.focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('returns to the iOS readings once a keyboard is measured again', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();

    field.focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
    resizeViewport(500);
    expect(appHeight()).toBe('500px');
    field.blur();
    resizeViewport(SCREEN.height);
    field.focus();
    expect(appHeight()).toBe(`${SCREEN.height}px`);
  });

  it('holds the shell and the focus still under a tap on Send', () => {
    vi.useFakeTimers();
    const field = mountField();
    const send = document.body.appendChild(document.createElement('button'));
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();
    field.focus();
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS + 1);

    send.dispatchEvent(new Event('touchstart', { bubbles: true }));
    expect(document.activeElement).toBe(field);
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('releases a ghost focus on a tap outside every control', () => {
    vi.useFakeTimers();
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();
    field.focus();
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS + 1);

    document.body.dispatchEvent(new Event('touchstart', { bubbles: true }));
    expect(document.activeElement).not.toBe(field);
    expect(appHeight()).toBe(`${SCREEN.height}px`);
  });

  it('keeps a field that has taken a key, wherever the tap lands', () => {
    vi.useFakeTimers();
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();
    field.focus();
    field.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS + 1);

    document.body.dispatchEvent(new Event('touchstart', { bubbles: true }));
    expect(document.activeElement).toBe(field);
  });

  it('drops a focus iOS kept across the square wake', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    field.focus();
    wakeThroughSquareReading();

    expect(document.activeElement).not.toBe(field);
    expect(appHeight()).toBe(`${SCREEN.height}px`);
  });

  it('remembers the square wake when the layout switch remounts the shell', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    setLayout(SCREEN.height, SCREEN.height);
    wake();
    for (const teardown of teardowns) teardown();
    setLayout(SCREEN.width, SCREEN.height);
    teardowns = [trackAppHeight()!, trackKeyboardFocus()];

    field.focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('still releases a ghost focus on a viewport that reports the keyboard', () => {
    vi.useFakeTimers();
    const field = mountField();
    healthyKeyboardCycle(field);
    field.focus();
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS + 1);

    document.body.dispatchEvent(new Event('touchstart', { bubbles: true }));
    expect(document.activeElement).not.toBe(field);
  });

  it('shows the relaunch notice only once the keys stay unreported', () => {
    vi.useFakeTimers();
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();
    const notice = () => toasts.value.find((t) => t.key === BLIND_NOTICE_KEY);
    expect(notice()).toBeUndefined();

    field.focus();
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS);
    expect(notice()).toBeDefined();
  });

  it('shows the relaunch notice when the turn happens under a focused field', () => {
    vi.useFakeTimers();
    const field = mountField();
    healthyKeyboardCycle(field);
    field.focus();
    resizeViewport(KEYS_UP);

    setLayout(SCREEN.width, SCREEN.width);
    viewport.height = SCREEN.width;
    window.dispatchEvent(new Event('resize'));
    setLayout(SCREEN.width, SCREEN.height);
    resizeViewport(0);
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS);

    expect(document.activeElement).toBe(field);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeDefined();
  });

  it('trusts an ordinary wake, and a square window that no screen side matches', () => {
    const field = mountField();
    healthyKeyboardCycle(field);
    wake();
    wakeThroughSquareReading(390);

    field.focus();
    expect(appHeight()).toBe(`${SCREEN.height}px`);
  });

  it('trusts a square window off iOS', () => {
    platform.ios = false;
    const field = mountField();
    healthyKeyboardCycle(field);
    wakeThroughSquareReading();

    field.focus();
    expect(appHeight()).toBe(`${SCREEN.height}px`);
  });
});
