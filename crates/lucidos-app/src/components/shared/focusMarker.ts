
import { watchUserAction } from '../../utils/userAction';
import { isReducedMotion, scaledDurationMs } from '../../utils/motion';
import { workspaceState } from '../../store/workspaceState';
import { onRunEnd, runTimeout, whileRun } from '../../store/workspaceRun';

const NAV_FOCUS_STUCK_CLASS = 'nav-focus-stuck';
const NAV_FOCUS_FADING_CLASS = 'nav-focus-fading';
export const NAV_FOCUS_FADE_MS = 800;

export const NAV_FOCUS_RAMP_MS = 450;

export const NAV_FOCUS_HOLD_MS = 2000;

const _markedEl = workspaceState<HTMLElement | null>(() => null);
const _refLive = workspaceState(() => false);
const _teardown = workspaceState<(() => void) | null>(() => null);
const _holdOver = workspaceState(() => false);
const _dismissQueued = workspaceState(() => false);
const _cancelRefExpiry = workspaceState<(() => void) | null>(() => null);
const _generation = workspaceState(() => 0);

export function hasNavFocus(): boolean {
  return navFocusElement() !== null;
}

export function navFocusElement(): HTMLElement | null {
  return _refLive.current ? _markedEl.current : null;
}

function retireRefNextFrame(gen: number, dropEl: boolean): void {
  _cancelRefExpiry.current?.();
  _cancelRefExpiry.current = null;
  const expire = () => {
    if (_generation.current !== gen) return;
    _refLive.current = false;
    if (dropEl) _markedEl.current = null;
  };
  if (typeof requestAnimationFrame === 'function') {
    const raf = requestAnimationFrame(whileRun(expire));
    _cancelRefExpiry.current = () => cancelAnimationFrame(raf);
  } else {
    expire();
  }
}

export function applyNavFocus(el: HTMLElement, opts?: { settleGuard?: () => boolean }): void {
  clearNavFocus();
  el.classList.remove(NAV_FOCUS_FADING_CLASS);
  el.classList.add(NAV_FOCUS_STUCK_CLASS);
  _markedEl.current = el;
  _refLive.current = true;
  _generation.current++;
  _holdOver.current = false;
  _dismissQueued.current = false;

  const gen = _generation.current;
  const settleGuard = opts?.settleGuard;
  onRunEnd(clearNavFocus);
  const removeListeners = watchUserAction(whileRun(() => {
    if (settleGuard?.()) return;
    if (!_holdOver.current) {
      if (_dismissQueued.current) return;
      _dismissQueued.current = true;
      retireRefNextFrame(gen, false);
      return;
    }
    fadeOutNavFocus();
  }));

  const holdTimer = runTimeout(
    () => {
      if (_generation.current !== gen) return;
      _holdOver.current = true;
      if (_dismissQueued.current) fadeOutNavFocus();
    },
    scaledDurationMs(NAV_FOCUS_RAMP_MS) + NAV_FOCUS_HOLD_MS,
  );

  _teardown.current = () => {
    removeListeners();
    clearTimeout(holdTimer);
  };
}

function fadeOutNavFocus(): void {
  const el = _markedEl.current;
  if (!el) return;
  _teardown.current?.();
  _teardown.current = null;

  const reduced = isReducedMotion();
  if (reduced) {
    el.classList.remove(NAV_FOCUS_STUCK_CLASS);
    el.classList.remove(NAV_FOCUS_FADING_CLASS);
  } else {
    el.classList.add(NAV_FOCUS_FADING_CLASS);
  }

  const gen = _generation.current;
  retireRefNextFrame(gen, reduced);

  if (reduced) return;

  const fadeTimer = runTimeout(() => {
    if (_generation.current !== gen) return;
    el.classList.remove(NAV_FOCUS_STUCK_CLASS);
    el.classList.remove(NAV_FOCUS_FADING_CLASS);
    _markedEl.current = null;
    _refLive.current = false;
    _teardown.current = null;
  }, scaledDurationMs(NAV_FOCUS_FADE_MS));
  _teardown.current = () => clearTimeout(fadeTimer);
}

export function clearNavFocus(): void {
  if (_teardown.current) {
    _teardown.current();
    _teardown.current = null;
  }
  _cancelRefExpiry.current?.();
  _cancelRefExpiry.current = null;
  if (_markedEl.current) {
    _markedEl.current.classList.remove(NAV_FOCUS_STUCK_CLASS);
    _markedEl.current.classList.remove(NAV_FOCUS_FADING_CLASS);
    _markedEl.current = null;
  }
  _refLive.current = false;
  _generation.current++;
}
