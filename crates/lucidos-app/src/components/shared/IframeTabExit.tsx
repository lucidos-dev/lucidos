import { firstPaneTabStop, visibleFocusables } from '../layout/paneFocus';
import { isMobile } from '../../utils/viewport';

const EXIT_SCOPE = '[data-overlay-panel], .pane-content';

export function IframeTabExit() {
  return <span class="visually-hidden" tabIndex={0} data-role="iframe-tab-exit" onFocus={onIframeTabExitFocus} />;
}

export function onIframeTabExitFocus(e: Pick<FocusEvent, 'currentTarget' | 'relatedTarget'>): void {
  const stop = e.currentTarget as HTMLElement;
  const frame = stop.previousElementSibling as HTMLElement | null;
  const from = e.relatedTarget as Node | null;
  if (from && from !== frame) {
    frame?.focus({ preventScroll: true });
    return;
  }
  const scope = stop.closest<HTMLElement>(EXIT_SCOPE);
  if (!scope) return;
  const rest = visibleFocusables(scope).filter((el) => el !== stop);
  const next = rest.find((el) => stop.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING);
  const paneStart = scope.matches('.pane-content') && !isMobile() ? firstPaneTabStop('content') : undefined;
  (next ?? (paneStart === stop ? undefined : paneStart) ?? rest[0])?.focus({ preventScroll: true });
}
