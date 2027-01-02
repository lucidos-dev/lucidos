import { pageState } from '../../store/workspaceState';
import { foldViewportReading, relayoutShell, type CoverWatch, type ViewportSample } from './keyboardCloseRelayout';

const watch = pageState<CoverWatch>(null);

const closedAt = pageState<number | null>(null);
const closeRelaidOut = pageState(false);
const closes = pageState(0);
const closePath = pageState<ClosePath | null>(null);

const WAKE_ECHO_MS = 600;
const wakeEchoUntil = pageState(0);

export type ClosePath = 'resize' | 'wake' | 'poll';

export interface KeyboardCloseState {
  at: number | null;
  relaidOut: boolean;
  closes: number;
  path: ClosePath | null;
}

export function keyboardCloseState(): KeyboardCloseState {
  return { at: closedAt.current, relaidOut: closeRelaidOut.current, closes: closes.current, path: closePath.current };
}

function recordClose(path: ClosePath, now: number): void {
  closedAt.current = now;
  closePath.current = path;
  closes.current += 1;
  closeRelaidOut.current = relayoutShell();
}

function retireClose(): void {
  closedAt.current = null;
  closeRelaidOut.current = false;
  closePath.current = null;
}

function takeReading(sample: ViewportSample, path: ClosePath, now: number): void {
  const folded = foldViewportReading(watch.current, sample);
  if (folded.covered && now < wakeEchoUntil.current) return;
  watch.current = folded.watch;
  if (folded.covered) retireClose();
  if (folded.closed) recordClose(path, now);
}

export function noteViewportResize(sample: ViewportSample, now = Date.now()): void {
  takeReading(sample, 'resize', now);
}

export function notePolledViewport(sample: ViewportSample, now = Date.now()): void {
  takeReading(sample, 'poll', now);
}

function openWakeWindow(now: number): boolean {
  const paired = now < wakeEchoUntil.current;
  wakeEchoUntil.current = now + WAKE_ECHO_MS;
  return paired && closedAt.current !== null;
}

export function noteWakeViewport(sample: ViewportSample, now = Date.now()): void {
  if (openWakeWindow(now)) return;
  takeReading(sample, 'wake', now);
}

export function noteKeyboardClosed(now = Date.now()): void {
  if (openWakeWindow(now)) return;
  watch.current = null;
  recordClose('wake', now);
}

export function resetKeyboardCloseState(): void {
  watch.current = null;
  closedAt.current = null;
  closeRelaidOut.current = false;
  closes.current = 0;
  closePath.current = null;
  wakeEchoUntil.current = 0;
}
