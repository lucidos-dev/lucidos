// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { KEYBOARD_BAND_STORAGE_KEY, KEYBOARD_RISE_GRACE_MS, trackAppHeight, trackKeyboardFocus } from '../MobileSwipeContainer';
import { resetKeyboardCloseState } from '../keyboardCloseRelayout';
import { nativeKeyboardMoving } from '../../../utils/dom';
import { resetNativeKeyboardForTest } from '../../../utils/nativeKeyboard';
import { motionPreference } from '../../../utils/motion';
import { installFakeIosShell, keyboardChanged, type FakeIosShell } from '../../../utils/__tests__/fakeIosShell';

const SCREEN_PX = 874;
const KEYS_PX = 336;
const MOVE_MS = 250;
const TRANSCRIPT_PX = 700;
const LIFTED = `calc(100dvh - ${KEYS_PX}px)`;

interface Played {
  el: Element;
  from: string;
  to: string;
  timing: KeyframeAnimationOptions;
  finish(): void;
  cancelled: boolean;
}

const root = document.documentElement;
let shell: FakeIosShell | null = null;
let teardowns: (() => void)[] = [];
let viewport: EventTarget & { height: number; offsetTop: number };
let played: Played[] = [];
let heightWrites: string[] = [];

const appHeight = () => root.style.getPropertyValue('--app-height');

function misreadViewport(height: number) {
  viewport.height = height;
  viewport.dispatchEvent(new Event('resize'));
  window.dispatchEvent(new Event('resize'));
}

function pixels(transform: string): number {
  return Number.parseFloat(transform.replace('translateY(', ''));
}

function mountThread(contentPx = 3000) {
  document.body.innerHTML = `
    <div class="mobile-swipe-pane"><div class="thread-pane">
      <div class="thread-content-wrap">
        <div class="thread-content visible"><p></p></div>
        <button class="scroll-to-bottom"></button>
      </div>
      <div class="prompt-area"><textarea></textarea></div>
    </div></div>
    <input id="elsewhere" type="text">`;
  const transcript = document.querySelector<HTMLElement>('.thread-content')!;
  const composer = document.querySelector<HTMLElement>('.prompt-area')!;
  const covered = () => Number.parseFloat(/- ([\d.]+)px/.exec(appHeight())?.[1] ?? '0');
  const clientPx = () => TRANSCRIPT_PX - covered();
  let scrollTop = Math.max(0, contentPx - TRANSCRIPT_PX);
  const lastDrawn = (el: Element) => {
    const running = played.filter((p) => p.el === el && !p.cancelled).pop();
    return running ? drawnOffsets.get(el) ?? pixels(running.from) : 0;
  };
  Object.defineProperties(transcript, {
    clientHeight: { get: clientPx, configurable: true },
    scrollHeight: { get: () => Math.max(contentPx, clientPx()), configurable: true },
    scrollTop: {
      get: () => Math.min(scrollTop, Math.max(0, contentPx - clientPx())),
      set: (top: number) => { scrollTop = Math.max(0, Math.min(top, contentPx - clientPx())); },
      configurable: true,
    },
  });
  const rect = (top: number, height: number) => ({ top, bottom: top + height, height }) as DOMRect;
  transcript.getBoundingClientRect = () => rect(lastDrawn(transcript), clientPx());
  transcript.firstElementChild!.getBoundingClientRect = () =>
    rect(lastDrawn(transcript) - transcript.scrollTop, contentPx);
  composer.getBoundingClientRect = () => rect(lastDrawn(composer) + clientPx(), 90);
  return { transcript, composer, field: composer.querySelector('textarea')! };
}

const drawnOffsets = new Map<Element, number>();

function moveOf(el: Element): { from: number; to: number } {
  const last = played.filter((p) => p.el === el).pop()!;
  return { from: pixels(last.from), to: pixels(last.to) };
}

function startTracking() {
  teardowns.push(trackAppHeight()!, trackKeyboardFocus());
}

beforeEach(() => {
  vi.useFakeTimers();
  played = [];
  drawnOffsets.clear();
  motionPreference.value = 'full';
  viewport = Object.assign(new EventTarget(), { height: SCREEN_PX, offsetTop: 0 });
  Object.defineProperty(window, 'visualViewport', { value: viewport, configurable: true });
  Object.defineProperty(window, 'innerHeight', { value: SCREEN_PX, configurable: true });
  Object.defineProperty(HTMLElement.prototype, 'animate', {
    configurable: true,
    value(this: HTMLElement, frames: Keyframe[], timing: KeyframeAnimationOptions) {
      const animation = { onfinish: null as (() => void) | null, cancel: () => { entry.cancelled = true; } };
      const entry: Played = {
        el: this,
        from: String(frames[0].transform),
        to: String(frames[1].transform),
        timing,
        cancelled: false,
        finish: () => animation.onfinish?.(),
      };
      played.push(entry);
      return animation;
    },
  });
  heightWrites = [];
  const set = root.style.setProperty.bind(root.style);
  vi.spyOn(root.style, 'setProperty').mockImplementation((name, value, priority) => {
    if (name === '--app-height') heightWrites.push(String(value));
    set(name, value, priority);
  });
});

afterEach(() => {
  for (const teardown of teardowns.splice(0)) teardown();
  resetNativeKeyboardForTest();
  resetKeyboardCloseState();
  shell?.remove();
  shell = null;
  document.body.innerHTML = '';
  delete (HTMLElement.prototype as { animate?: unknown }).animate;
  localStorage.clear();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe('the phone layout outside the shell', () => {
  it('adds no shell listener and keeps the pixel height', () => {
    const listen = vi.spyOn(window, 'addEventListener');
    startTracking();
    expect(listen.mock.calls.map(([type]) => type)).not.toContain('lucidos-shell');
    expect(appHeight()).toBe(`${SCREEN_PX}px`);
  });
});

describe('the phone layout inside the shell', () => {
  beforeEach(() => {
    shell = installFakeIosShell();
  });

  it('takes the keyboard over once', () => {
    startTracking();
    teardowns.push(trackAppHeight()!);
    expect(shell!.posted).toEqual([{ type: 'keyboard-owned' }]);
  });

  it('follows the viewport until the shell speaks', () => {
    startTracking();
    expect(appHeight()).toBe(`${SCREEN_PX}px`);
    shell!.send(keyboardChanged(0));
    expect(appHeight()).toBe('100dvh');
  });

  it('ignores every viewport reading once the shell has spoken', () => {
    const { field } = mountThread();
    startTracking();
    shell!.send(keyboardChanged(0));
    field.focus();
    misreadViewport(478);
    expect(appHeight()).toBe('100dvh');
    shell!.send(keyboardChanged(KEYS_PX));
    for (const height of [SCREEN_PX, 0, -33554432, 402]) {
      misreadViewport(height);
      document.dispatchEvent(new Event('visibilitychange'));
      expect(appHeight()).toBe(LIFTED);
      expect(root.style.getPropertyValue('--keyboard-band')).toBe(`${KEYS_PX}px`);
      expect(root.hasAttribute('data-keyboard-shrunk')).toBe(true);
    }
    expect(document.activeElement).toBe(field);
    expect(localStorage.getItem(KEYBOARD_BAND_STORAGE_KEY)).toBeNull();
  });

  it('keeps focus on a tap outside the field while the native keys are up', () => {
    const { field, transcript } = mountThread();
    startTracking();
    shell!.send(keyboardChanged(0));
    field.focus();
    shell!.send(keyboardChanged(KEYS_PX));
    vi.advanceTimersByTime(KEYBOARD_RISE_GRACE_MS + 1);
    transcript.dispatchEvent(new Event('touchstart', { bubbles: true }));
    expect(document.activeElement).toBe(field);
  });

  it('restores every style when the phone layout goes', () => {
    startTracking();
    shell!.send(keyboardChanged(KEYS_PX));
    for (const teardown of teardowns.splice(0)) teardown();
    expect(root.getAttribute('style') ?? '').not.toMatch(/app-height|keyboard-band/);
    expect(root.hasAttribute('data-keyboard-shrunk')).toBe(false);
  });

  describe('with the composer focused', () => {
    let thread: ReturnType<typeof mountThread>;

    const open = (contentPx?: number) => {
      thread = mountThread(contentPx);
      startTracking();
      shell!.send(keyboardChanged(0));
      thread.field.focus();
      heightWrites = [];
    };

    it('raises the box and transcript by transform, then lays out once', () => {
      open();
      shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
      expect(heightWrites).toEqual([]);
      expect(moveOf(thread.composer)).toEqual({ from: 0, to: -KEYS_PX });
      expect(moveOf(thread.transcript)).toEqual({ from: 0, to: -KEYS_PX });
      expect(played.every((p) => p.timing.duration === MOVE_MS)).toBe(true);
      expect(nativeKeyboardMoving.value).toBe(true);

      played[0].finish();
      vi.advanceTimersByTime(1000);
      expect(heightWrites).toEqual([LIFTED]);
      expect(played.every((p) => p.cancelled)).toBe(true);
      expect(nativeKeyboardMoving.value).toBe(false);
    });

    it('lays out even when the animation never reports its end', () => {
      open();
      shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
      vi.advanceTimersByTime(MOVE_MS + 200);
      expect(heightWrites).toEqual([LIFTED]);
    });

    it('keeps the transcript where the rise left it, and puts it back on the fall', () => {
      open();
      thread.transcript.scrollTop = 1000;
      shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
      played[0].finish();
      expect(thread.transcript.scrollTop).toBe(1000 + KEYS_PX);

      thread.field.blur();
      shell!.send(keyboardChanged(0, MOVE_MS));
      expect(heightWrites).toEqual([LIFTED, '100dvh']);
      expect(thread.transcript.scrollTop).toBe(1000);
      expect(moveOf(thread.composer)).toEqual({ from: -KEYS_PX, to: 0 });
      expect(moveOf(thread.transcript)).toEqual({ from: -KEYS_PX, to: 0 });
      vi.advanceTimersByTime(1000);
      expect(heightWrites).toHaveLength(2);
    });

    it('moves a short transcript only as far as the keys would cover it', () => {
      open(500);
      shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
      expect(moveOf(thread.composer).to).toBe(-KEYS_PX);
      expect(moveOf(thread.transcript).to).toBe(-(KEYS_PX - (TRANSCRIPT_PX - 500)));
    });

    it('turns back from where it is when the keys close mid-rise, with no layout', () => {
      open();
      shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
      drawnOffsets.set(thread.composer, -120);
      drawnOffsets.set(thread.transcript, -120);
      shell!.send(keyboardChanged(0, MOVE_MS));
      expect(moveOf(thread.composer)).toEqual({ from: -120, to: 0 });
      vi.advanceTimersByTime(1000);
      expect(heightWrites).toEqual([]);
      expect(nativeKeyboardMoving.value).toBe(false);
    });

    it('goes on from where it is when the keys grow mid-rise', () => {
      open();
      shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
      drawnOffsets.set(thread.composer, -120);
      shell!.send(keyboardChanged(KEYS_PX + 50, MOVE_MS));
      expect(moveOf(thread.composer)).toEqual({ from: -120, to: -KEYS_PX - 50 });
      vi.advanceTimersByTime(1000);
      expect(heightWrites).toEqual([`calc(100dvh - ${KEYS_PX + 50}px)`]);
    });

    it.each([
      ['reduced motion', () => { motionPreference.value = 'reduce'; }, MOVE_MS],
      ['a move with no duration', () => {}, 0],
    ])('lays out at once for %s', (_case, arrange, durationMs) => {
      arrange();
      open();
      shell!.send(keyboardChanged(KEYS_PX, durationMs));
      expect(played).toEqual([]);
      expect(heightWrites).toEqual([LIFTED]);
      shell!.send(keyboardChanged(0, durationMs));
      expect(played).toEqual([]);
      expect(heightWrites).toEqual([LIFTED, '100dvh']);
    });
  });

  it('lays out at once for a field outside the composer', () => {
    mountThread();
    startTracking();
    shell!.send(keyboardChanged(0));
    document.querySelector<HTMLElement>('#elsewhere')!.focus();
    heightWrites = [];
    shell!.send(keyboardChanged(KEYS_PX, MOVE_MS));
    expect(played).toEqual([]);
    expect(heightWrites).toEqual([LIFTED]);
    expect(nativeKeyboardMoving.value).toBe(false);
  });
});
