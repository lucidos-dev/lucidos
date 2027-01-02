
import { isTauri } from './platform';
import { pageState } from '../store/workspaceState';

export function shouldSuppressDragStart(target: EventTarget | null): boolean {
  const el = target as { closest?: (sel: string) => unknown } | null;
  if (!el || typeof el.closest !== 'function') return true;
  return el.closest('[draggable="true"]') == null;
}

const installed = pageState(false);

export function installNoDrag(): void {
  if (installed.current) return;
  installed.current = true;
  if (!isTauri()) return;
  document.addEventListener(
    'dragstart',
    (e) => {
      if (shouldSuppressDragStart(e.target)) e.preventDefault();
    },
    { capture: true },
  );
}
