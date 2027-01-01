// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { trackAppHeight, KEYBOARD_BAND_STORAGE_KEY, KEYBOARD_RISE_GRACE_MS } from '../MobileSwipeContainer';
import { resetKeyboardCloseState } from '../keyboardCloseRelayout';
import { toasts, engineRestarting } from '../../../store/store';

const BLIND_NOTICE_KEY = 'ios-blind-viewport';
const BLIND_NOTICE_TEXT = 'iOS display glitch detected. Turning the device can cause it. If typing flickers, close and reopen Lucidos.';

const PORTRAIT = { width: 402, height: 874 };
const KEYS_UP = 478;

let viewport: EventTarget & { height: number; offsetTop: number };
let teardown: (() => void) | undefined;

const appHeight = () => document.documentElement.style.getPropertyValue('--app-height');
const band = () => document.documentElement.style.getPropertyValue('--keyboard-band');
const resizeViewport = (height: number) => {
  viewport.height = height;
  viewport.dispatchEvent(new Event('resize'));
};
const mountField = () => {
  const field = document.createElement('textarea');
  document.body.appendChild(field);
  return field;
};
const launch = (vvHeight: number) => {
  viewport = Object.assign(new EventTarget(), { height: vvHeight, offsetTop: 0 });
  Object.defineProperty(window, 'visualViewport', { value: viewport, configurable: true });
  teardown = trackAppHeight();
};

describe('trackAppHeight with a blind visual viewport', () => {
  beforeEach(() => {
    vi.stubGlobal('scrollTo', () => {});
    localStorage.clear();
    toasts.value = [];
    engineRestarting.value = false;
    Object.defineProperty(window, 'innerWidth', { value: PORTRAIT.width, configurable: true });
    Object.defineProperty(window, 'innerHeight', { value: PORTRAIT.height, configurable: true });
  });

  afterEach(() => {
    teardown?.();
    teardown = undefined;
    resetKeyboardCloseState();
    toasts.value = [];
    document.body.innerHTML = '';
    localStorage.clear();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('shrinks the shell by the remembered keyboard on focus, after a zero-height launch', () => {
    localStorage.setItem(KEYBOARD_BAND_STORAGE_KEY, JSON.stringify({ portrait: PORTRAIT.height - KEYS_UP }));
    launch(0);
    viewport.height = PORTRAIT.height;

    mountField().focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
    expect(band()).toBe(`${PORTRAIT.height - KEYS_UP}px`);
  });

  it('falls back to the assumed keyboard when none was ever measured', () => {
    launch(0);
    mountField().focus();
    expect(appHeight()).toBe(`${PORTRAIT.height - Math.round(PORTRAIT.height * 0.45)}px`);
  });

  it('gives the full height back when the field lets go', () => {
    launch(0);
    const field = mountField();
    field.focus();
    field.blur();
    expect(appHeight()).toBe(`${PORTRAIT.height}px`);
    expect(band()).toBe('0px');
  });

  it('trusts the viewport again once it measures a keyboard', () => {
    launch(0);
    const field = mountField();
    field.focus();
    resizeViewport(500);
    expect(appHeight()).toBe('500px');

    field.blur();
    resizeViewport(PORTRAIT.height);
    field.focus();
    expect(appHeight()).toBe(`${PORTRAIT.height}px`);
  });

  it('remembers a measured keyboard across launches', () => {
    launch(PORTRAIT.height);
    const field = mountField();
    field.focus();
    resizeViewport(KEYS_UP);
    field.blur();
    resizeViewport(PORTRAIT.height);
    teardown?.();
    document.body.innerHTML = '';

    launch(0);
    mountField().focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('goes blind on a zero that follows real readings, before any keyboard was measured', () => {
    localStorage.setItem(KEYBOARD_BAND_STORAGE_KEY, JSON.stringify({ portrait: PORTRAIT.height - KEYS_UP }));
    launch(PORTRAIT.height);
    resizeViewport(812);
    resizeViewport(0);
    viewport.height = PORTRAIT.height;

    mountField().focus();
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('goes blind on a negative reading', () => {
    launch(PORTRAIT.height);
    resizeViewport(-33554432);

    mountField().focus();
    expect(appHeight()).toBe(`${PORTRAIT.height - Math.round(PORTRAIT.height * 0.45)}px`);
  });

  it('takes a wake zero after a measured keyboard as transient, not blind', () => {
    launch(PORTRAIT.height);
    const field = mountField();
    field.focus();
    resizeViewport(KEYS_UP);
    field.blur();
    resizeViewport(PORTRAIT.height);
    viewport.height = 0;
    document.dispatchEvent(new Event('visibilitychange'));
    viewport.height = PORTRAIT.height;

    mountField().focus();
    expect(appHeight()).toBe(`${PORTRAIT.height}px`);
  });

  it('blurs a focus iOS kept across a wake while blind', () => {
    launch(0);
    const field = mountField();
    field.focus();
    viewport.height = PORTRAIT.height;

    document.dispatchEvent(new Event('visibilitychange'));
    expect(document.activeElement).not.toBe(field);
    expect(appHeight()).toBe(`${PORTRAIT.height}px`);
  });

  it('leaves a seeing viewport to its own readings', () => {
    launch(PORTRAIT.height);
    mountField().focus();
    expect(appHeight()).toBe(`${PORTRAIT.height}px`);
    resizeViewport(KEYS_UP);
    expect(appHeight()).toBe(`${KEYS_UP}px`);
  });

  it('shows the broken-viewport notice immediately once on a negative reading', () => {
    launch(PORTRAIT.height);
    resizeViewport(-33554432);

    const notice = toasts.value.find((t) => t.key === BLIND_NOTICE_KEY);
    expect(notice?.type).toBe('info');
    expect(notice?.message).toBe(BLIND_NOTICE_TEXT);
    expect(notice?.persistent).toBe(true);

    toasts.value = [];
    resizeViewport(-33554432);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();
  });

  it('waits the grace period when a zero reading occurs while a keyboard field is focused', () => {
    vi.useFakeTimers();
    launch(0);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();

    mountField().focus();
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();

    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS);
    const notice = toasts.value.find((t) => t.key === BLIND_NOTICE_KEY);
    expect(notice?.message).toBe(BLIND_NOTICE_TEXT);
  });

  it('shows the notice on a negative reading even after a prior keyboard measurement', () => {
    launch(PORTRAIT.height);
    const field = mountField();
    field.focus();
    resizeViewport(KEYS_UP);
    field.blur();
    resizeViewport(PORTRAIT.height);

    resizeViewport(-33554432);
    const notice = toasts.value.find((t) => t.key === BLIND_NOTICE_KEY);
    expect(notice?.message).toBe(BLIND_NOTICE_TEXT);
  });

  it('shows the notice even while the workspace is unavailable', () => {
    engineRestarting.value = true;
    launch(PORTRAIT.height);
    resizeViewport(-33554432);

    const notice = toasts.value.find((t) => t.key === BLIND_NOTICE_KEY);
    expect(notice?.message).toBe(BLIND_NOTICE_TEXT);
    engineRestarting.value = false;
  });

  it('does not show the notice when the viewport shrunk without firing resize before the grace period ends', () => {
    vi.useFakeTimers();
    launch(0);
    viewport.height = PORTRAIT.height;

    const field = mountField();
    field.focus();
    viewport.height = KEYS_UP;
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS);

    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();

    viewport.height = PORTRAIT.height;
    field.blur();
    expect(appHeight()).toBe(`${PORTRAIT.height}px`);
  });

  it('does not show the notice on a transient boot zero that shrinks within the grace period', () => {
    vi.useFakeTimers();
    launch(0);
    viewport.height = PORTRAIT.height;

    mountField().focus();
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();

    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS - 100);
    resizeViewport(KEYS_UP);
    vi.advanceTimersByTime(200);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();
  });

  it('cancels the boot-zero grace timer on blur before the grace period elapses', () => {
    vi.useFakeTimers();
    launch(0);
    viewport.height = PORTRAIT.height;

    const field = mountField();
    field.focus();
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS - 100);
    field.blur();
    vi.advanceTimersByTime(200);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();
  });

  it('shows the notice after the grace period when a boot zero stays unshrunk while focused', () => {
    vi.useFakeTimers();
    launch(0);
    viewport.height = PORTRAIT.height;

    mountField().focus();
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS - 1);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();

    vi.advanceTimersByTime(1);
    const notice = toasts.value.find((t) => t.key === BLIND_NOTICE_KEY);
    expect(notice?.message).toBe(BLIND_NOTICE_TEXT);
  });

  it('dismisses the notice if the viewport later recovers or on teardown', () => {
    launch(PORTRAIT.height);
    resizeViewport(-33554432);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeDefined();

    mountField().focus();
    resizeViewport(KEYS_UP);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();

    teardown?.();
    launch(PORTRAIT.height);
    resizeViewport(-33554432);
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeDefined();

    teardown?.();
    teardown = undefined;
    expect(toasts.value.find((t) => t.key === BLIND_NOTICE_KEY)).toBeUndefined();
  });
});
