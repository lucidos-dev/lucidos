import { pageOwned, pageState } from '../store/workspaceState';

type Listener = () => void;

const wakeListeners = pageOwned(new Set<Listener>());
const hideListeners = pageOwned(new Set<Listener>());

const installed = pageState(false);
const away = pageState(false);
const hides = pageState(0);
const watched = pageState(false);

function fire(listeners: Set<Listener>): void {
  for (const cb of [...listeners]) cb();
}

function goAway(): void {
  if (away.current) return;
  away.current = true;
  hides.current += 1;
  fire(hideListeners);
}

function comeBack(): void {
  if (!away.current) return;
  away.current = false;
  fire(wakeListeners);
}

function onVisibilityChange(): void {
  if (typeof document === 'undefined') return;
  if (document.visibilityState === 'hidden') goAway();
  else comeBack();
}

const boundDoc = pageState<typeof document | null>(null);
const boundWin = pageState<typeof window | null>(null);

function install(): void {
  if (installed.current) return;
  if (typeof document === 'undefined' || typeof window === 'undefined') return;
  if (typeof document.addEventListener !== 'function') return;
  if (typeof window.addEventListener !== 'function') return;
  installed.current = true;
  boundDoc.current = document;
  boundWin.current = window;
  away.current = document.visibilityState === 'hidden';
  boundDoc.current.addEventListener('visibilitychange', onVisibilityChange);
  boundWin.current.addEventListener('pagehide', goAway);
  boundWin.current.addEventListener('pageshow', comeBack);
  boundWin.current.addEventListener('focus', comeBack);
}

function uninstallIfIdle(): void {
  if (!installed.current || watched.current || wakeListeners.size > 0 || hideListeners.size > 0) return;
  installed.current = false;
  boundDoc.current?.removeEventListener('visibilitychange', onVisibilityChange);
  boundWin.current?.removeEventListener('pagehide', goAway);
  boundWin.current?.removeEventListener('pageshow', comeBack);
  boundWin.current?.removeEventListener('focus', comeBack);
  boundDoc.current = null;
  boundWin.current = null;
}

function subscribe(listeners: Set<Listener>, cb: Listener): () => void {
  install();
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
    uninstallIfIdle();
  };
}

export function onPageWake(cb: Listener): () => void {
  return subscribe(wakeListeners, cb);
}

export function onPageHide(cb: Listener): () => void {
  return subscribe(hideListeners, cb);
}

export function watchPageAway(): () => boolean {
  watched.current = true;
  install();
  const awayAtStart = away.current;
  const hidesAtStart = hides.current;
  return () => awayAtStart || away.current || hides.current !== hidesAtStart;
}

export function _resetPageVisitForTesting(): void {
  wakeListeners.clear();
  hideListeners.clear();
  watched.current = false;
  uninstallIfIdle();
  away.current = false;
}
