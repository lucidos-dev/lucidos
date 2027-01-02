import { effect, untracked } from '@preact/signals';
import { holdAcrossRelayout, honourAnchoredMutation } from '../chat/scrollState';
import { isReducedMotion } from '../../utils/motion';
import { nativeKeyboard, nativeKeyboardMoving, type NativeKeyboard } from '../../utils/dom';
import { pageTimeout } from '../../store/workspaceRun';

const COMPOSER = '.mobile-swipe-pane .prompt-area';
const TRANSCRIPT = '.mobile-swipe-pane .thread-content.visible';
const SCROLL_DOWN = '.mobile-swipe-pane .scroll-to-bottom';

const IOS_KEYBOARD_CURVE = 'cubic-bezier(0.38, 0.7, 0.125, 1)';
const LANDING_SLACK_MS = 100;
const STILL_PX = 0.5;

export interface KeyboardBand {
  set(px: number): void;
  clear(): void;
}

interface MovingPiece {
  el: HTMLElement;
  top(): number;
  liftFor(risePx: number): number;
}

function topOf(el: Element): number {
  return el.getBoundingClientRect().top;
}

function contentHeightOf(scroller: HTMLElement): number {
  if (scroller.scrollHeight > scroller.clientHeight) return scroller.scrollHeight;
  const top = topOf(scroller) + scroller.clientTop;
  const bottoms = Array.from(scroller.children, (child) => child.getBoundingClientRect().bottom - top);
  return Math.max(0, ...bottoms) + (parseFloat(getComputedStyle(scroller).paddingBottom) || 0);
}

function scrolledLift(scroller: HTMLElement, risePx: number): number {
  const room = contentHeightOf(scroller) - (scroller.clientHeight - risePx) - scroller.scrollTop;
  return Math.max(0, Math.min(risePx, room));
}

function centredLift(content: HTMLElement, risePx: number): number {
  const free = (content.parentElement?.clientHeight ?? 0) - content.offsetHeight;
  return Math.max(0, Math.min(risePx, free)) / 2;
}

function movingPieces(): MovingPiece[] {
  const pieces: MovingPiece[] = [];
  for (const selector of [COMPOSER, SCROLL_DOWN]) {
    const el = document.querySelector<HTMLElement>(selector);
    if (el) pieces.push({ el, top: () => topOf(el), liftFor: (risePx) => risePx });
  }
  const transcript = document.querySelector<HTMLElement>(TRANSCRIPT);
  if (transcript) {
    const content = transcript.firstElementChild ?? transcript;
    const lift = transcript.closest('.compose-empty') ? centredLift : scrolledLift;
    pieces.push({ el: transcript, top: () => topOf(content), liftFor: (risePx) => lift(transcript, risePx) });
  }
  return pieces;
}

function composerHasFocus(): boolean {
  return document.activeElement?.closest(COMPOSER) != null;
}

function keepTranscriptBottom(relayout: () => void): void {
  const transcript = document.querySelector<HTMLElement>(TRANSCRIPT);
  const before = transcript && { height: transcript.clientHeight, top: transcript.scrollTop };
  relayout();
  if (!transcript || !before) return;
  const grewPx = transcript.clientHeight - before.height;
  if (grewPx === 0) return;
  holdAcrossRelayout(transcript, Math.max(0, before.top - grewPx));
  honourAnchoredMutation(transcript);
}

export function trackNativeKeyboard(band: KeyboardBand): () => void {
  const root = document.documentElement;
  let laidOutPx = -1;
  let headedPx = 0;
  let composerLed = false;
  let animations: Animation[] = [];
  let landing: ReturnType<typeof setTimeout> | null = null;

  const write = (coveredPx: number) => {
    laidOutPx = coveredPx;
    root.toggleAttribute('data-keyboard-shrunk', coveredPx > 0);
    root.style.setProperty('--app-height', coveredPx > 0 ? `calc(100dvh - ${coveredPx}px)` : '100dvh');
    band.set(coveredPx);
  };

  const layOut = (coveredPx: number) => {
    if (coveredPx === laidOutPx) return;
    if (composerLed) keepTranscriptBottom(() => write(coveredPx));
    else write(coveredPx);
  };

  const stopMotion = () => {
    if (landing !== null) clearTimeout(landing);
    landing = null;
    for (const animation of animations) {
      animation.onfinish = null;
      animation.cancel();
    }
    animations = [];
  };

  const land = () => {
    stopMotion();
    layOut(headedPx);
    nativeKeyboardMoving.value = false;
  };

  const animate = (durationMs: number) => {
    const pieces = movingPieces().map((piece) => ({ ...piece, drawnTop: piece.top() }));
    stopMotion();
    if (headedPx < laidOutPx) layOut(headedPx);
    const risePx = headedPx - laidOutPx;
    const moves = pieces
      .map(({ el, top, liftFor, drawnTop }) => ({ el, from: drawnTop - top(), to: risePx > 0 ? -liftFor(risePx) : 0 }))
      .filter(({ from, to }) => Math.abs(from - to) >= STILL_PX);
    if (moves.length === 0) {
      land();
      return;
    }
    nativeKeyboardMoving.value = true;
    animations = moves.map(({ el, from, to }) => el.animate(
      [{ transform: `translateY(${from}px)` }, { transform: `translateY(${to}px)` }],
      { duration: durationMs, easing: IOS_KEYBOARD_CURVE, fill: 'forwards', composite: 'add' },
    ));
    animations[0].onfinish = land;
    landing = pageTimeout(land, durationMs + LANDING_SLACK_MS);
  };

  const follow = ({ coveredPx, durationMs }: NativeKeyboard) => {
    if (coveredPx > headedPx) composerLed = composerHasFocus();
    headedPx = coveredPx;
    const canAnimate = durationMs > 0 && !isReducedMotion() && typeof root.animate === 'function';
    if (composerLed && canAnimate && laidOutPx >= 0) animate(durationMs);
    else land();
  };

  const unfollow = effect(() => {
    const native = nativeKeyboard.value;
    if (native) untracked(() => follow(native));
  });

  return () => {
    unfollow();
    stopMotion();
    nativeKeyboardMoving.value = false;
    band.clear();
    root.style.removeProperty('--app-height');
    root.removeAttribute('data-keyboard-shrunk');
  };
}
