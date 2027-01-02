import { focusedPane, type FocusedPane } from '../../store/store';
import { getVisiblePromptInput } from '../chat/promptFocus';
import { isMobile } from '../../utils/viewport';
import { focusIfNeeded, isTextInput } from '../../utils/dom';
import { runTimeout } from '../../store/workspaceRun';

const PANE_SELECTOR: Record<FocusedPane, string> = {
  drawer: '.thread-drawer',
  thread: '.pane-thread',
  content: '.pane-content',
};

const DRAWER_OPEN = '[data-thread-drawer-open]';
const CONTENT_COLLAPSED = '[data-content-collapsed]';
const DRAWER_TOGGLE = '.app-header .thread-toggle-slot';
const DASHBOARD_TOGGLE = '.dashboard-rail-toggle-slot';

const PANE_BANDS: Record<FocusedPane, string[]> = {
  drawer: ['.app-header .threads-header', `:root${DRAWER_OPEN} ${DRAWER_TOGGLE}`, PANE_SELECTOR.drawer],
  thread: [
    `:root:not(${DRAWER_OPEN}) ${DRAWER_TOGGLE}`,
    '.app-header .pane-header-brand',
    `:root${CONTENT_COLLAPSED} ${DASHBOARD_TOGGLE}`,
    PANE_SELECTOR.thread,
  ],
  content: [
    '.app-header .content-header-elements',
    `:root:not(${CONTENT_COLLAPSED}) ${DASHBOARD_TOGGLE}`,
    PANE_SELECTOR.content,
  ],
};

function paneContainers(pane: FocusedPane): HTMLElement[] {
  return PANE_BANDS[pane].flatMap((selector) => {
    const el = document.querySelector<HTMLElement>(selector);
    return el ? [el] : [];
  });
}

export function firstPaneTabStop(pane: FocusedPane): HTMLElement | undefined {
  for (const container of paneContainers(pane)) {
    const first = visibleFocusables(container)[0];
    if (first) return first;
  }
}

const FOCUSABLE = [
  'a[href]', 'button:not([disabled])', 'input:not([disabled])', 'select:not([disabled])',
  'textarea:not([disabled])', 'iframe', 'summary', 'audio[controls]', 'video[controls]',
  '[contenteditable]:not([contenteditable="false"])', '[tabindex]',
].map((term) => `${term}:not([tabindex="-1"])`).join(', ');

function canTakeFocus(el: HTMLElement): boolean {
  if (el.getClientRects().length === 0 || el.closest('[inert]')) return false;
  if (typeof el.checkVisibility === 'function') return el.checkVisibility({ visibilityProperty: true });
  return getComputedStyle(el).visibility !== 'hidden';
}

export function visibleFocusables(container: HTMLElement): HTMLElement[] {
  const self = container.matches(FOCUSABLE) ? [container] : [];
  return [...self, ...container.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(canTakeFocus);
}

export function paneContainer(pane: FocusedPane): HTMLElement | null {
  return document.querySelector<HTMLElement>(PANE_SELECTOR[pane]);
}

export function paneHolding(el: Element): FocusedPane | null {
  const panes = Object.keys(PANE_SELECTOR) as FocusedPane[];
  return panes.find((pane) => el.closest(PANE_BANDS[pane].join(', '))) ?? null;
}

export function focusIntoPane(el: HTMLElement | null): void {
  if (!el) return;
  focusIfNeeded(el);
  if (document.activeElement !== el) return;
  const pane = paneHolding(el);
  if (pane) focusedPane.value = pane;
}

function overlayIsOpen(): boolean {
  return document.documentElement.hasAttribute('data-overlay-open');
}

export function focusIntoPaneUnlessOverlay(el: HTMLElement | null): void {
  if (!overlayIsOpen()) focusIntoPane(el);
}

export const PANE_FOCUS_REGION: Record<FocusedPane, string> = {
  drawer: '.thread-drawer-list > .thread-drawer-tree',
  thread: '.thread-view .thread-content',
  content: '.content-pane-body',
};

export function shouldReconcilePaneFocus(opts: {
  mobile: boolean;
  overlayOpen: boolean;
  focusInsidePane: boolean;
}): boolean {
  return !opts.mobile && !opts.overlayOpen && !opts.focusInsidePane;
}

const RECONCILE_MAX_FRAMES = 30;

function paneScrollRegion(pane: FocusedPane, container: HTMLElement): HTMLElement | null {
  if (pane === 'content') {
    const terminalInput = container.querySelector<HTMLElement>('.terminal-view .xterm-helper-textarea:not([disabled])');
    if (terminalInput && terminalInput.getClientRects().length > 0) return terminalInput;
  }
  const region = container.querySelector<HTMLElement>(PANE_FOCUS_REGION[pane]);
  return region && region.getClientRects().length > 0 ? region : null;
}

function forceFallbackTarget(pane: FocusedPane, container: HTMLElement): HTMLElement | null {
  if (pane === 'thread') {
    const prompt = getVisiblePromptInput();
    if (prompt && container.contains(prompt) && prompt.getClientRects().length > 0) return prompt;
  }
  return visibleFocusables(container)[0] ?? null;
}

function focusPaneSurface(pane: FocusedPane, force: boolean): void {
  if (isMobile()) return;
  if (force) focusedPane.value = pane;
  let frames = 0;
  const attempt = (): void => {
    if (focusedPane.value !== pane) return;
    const container = paneContainer(pane);
    if (!container) return;
    const active = document.activeElement;
    if (!force) {
      const focusInsidePane = active !== null && paneHolding(active) === pane;
      if (!shouldReconcilePaneFocus({ mobile: false, overlayOpen: overlayIsOpen(), focusInsidePane })) return;
      if (isTextInput(active)) return;
    }
    const scroll = paneScrollRegion(pane, container);
    if (scroll) {
      scroll.focus({ preventScroll: true });
      if (document.activeElement === scroll) return;
    } else if (force) {
      const fallback = forceFallbackTarget(pane, container);
      if (fallback) {
        fallback.focus({ preventScroll: true });
        if (document.activeElement === fallback) return;
      }
    } else {
      return;
    }
    if (++frames < RECONCILE_MAX_FRAMES) requestAnimationFrame(attempt);
  };
  requestAnimationFrame(attempt);
}

export function reconcilePaneFocus(pane: FocusedPane): void {
  focusPaneSurface(pane, false);
}

export function focusPaneMainControl(pane: FocusedPane): void {
  focusPaneSurface(pane, true);
}

export function navigationFocusTarget<T extends { classList: { contains(c: string): boolean } }>(
  focusables: T[],
): T | undefined {
  return focusables.find((el) => !el.classList.contains('explainer-btn')) ?? focusables[0];
}

export function focusFirstFocusableWithin(el: HTMLElement): void {
  if (isMobile()) return;
  requestAnimationFrame(() => {
    navigationFocusTarget(visibleFocusables(el))?.focus({ preventScroll: true });
  });
}

export function trapTargetIndex(
  count: number,
  activeIndex: number,
  shift: boolean,
): number | null {
  if (count === 0 || activeIndex < 0) return null;
  if (shift && activeIndex === 0) return count - 1;
  if (!shift && activeIndex === count - 1) return 0;
  return null;
}

export function paneTabTarget(
  count: number,
  activeIndex: number,
  shift: boolean,
  activeInPane: boolean,
): number | null {
  if (count === 0) return null;
  if (!activeInPane) return shift ? count - 1 : 0;
  return trapTargetIndex(count, activeIndex, shift);
}

export function tabTargetWithin(
  container: HTMLElement,
  focusables: HTMLElement[],
  active: Element | null,
  shift: boolean,
): number | null {
  const activeIndex = active ? focusables.indexOf(active as HTMLElement) : -1;
  const inside = !!active && container.contains(active);
  if (active && inside && activeIndex < 0 && focusables.length > 0) {
    const next = neighbourInOrder(focusables, active, shift);
    return next >= 0 ? next : shift ? focusables.length - 1 : 0;
  }
  return paneTabTarget(focusables.length, activeIndex, shift, inside);
}

function neighbourInOrder(focusables: HTMLElement[], active: Element, shift: boolean): number {
  const follows = (a: Node, b: Node) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
  if (!shift) return focusables.findIndex((el) => follows(active, el));
  for (let i = focusables.length - 1; i >= 0; i--) if (follows(focusables[i], active)) return i;
  return -1;
}

export function isContentPaneIframeFocus(el: Element | null): boolean {
  return !!el && el.tagName === 'IFRAME' && !!el.closest?.('.pane-content');
}

export function installPaneFocusTracking(): () => void {
  let leftByWindowBlur: Element | null = null;
  const onFocusIn = (e: FocusEvent): void => {
    const refocus = e.target === leftByWindowBlur;
    leftByWindowBlur = null;
    if (refocus || isMobile() || !(e.target instanceof Element)) return;
    const pane = paneHolding(e.target);
    if (pane) focusedPane.value = pane;
  };
  const onBlur = (): void => {
    leftByWindowBlur = document.activeElement;
    if (isMobile()) return;
    runTimeout(() => {
      if (isContentPaneIframeFocus(document.activeElement)) focusedPane.value = 'content';
    }, 0);
  };
  document.addEventListener('focusin', onFocusIn, true);
  window.addEventListener('blur', onBlur);
  return () => {
    document.removeEventListener('focusin', onFocusIn, true);
    window.removeEventListener('blur', onBlur);
  };
}

export function handlePaneTab(e: KeyboardEvent): boolean {
  if (isMobile()) return false;
  const active = document.activeElement;
  const bands = paneContainers(focusedPane.value);
  if (e.shiftKey) bands.reverse();
  const index = bands.findIndex((band) => band.contains(active));
  let target: HTMLElement | undefined;
  if (active && index >= 0) {
    const local = visibleFocusables(bands[index]);
    const current = local.indexOf(active as HTMLElement);
    const next = current < 0
      ? neighbourInOrder(local, active, e.shiftKey)
      : current + (e.shiftKey ? -1 : 1);
    if (local[next]) {
      if (current >= 0) return false;
      target = local[next];
    }
  }
  for (let offset = 1; !target && offset <= bands.length; offset++) {
    const stops = visibleFocusables(bands[(index + offset) % bands.length]);
    target = e.shiftKey ? stops[stops.length - 1] : stops[0];
  }
  if (!target) return false;
  target.focus({ preventScroll: true });
  return document.activeElement === target || document.activeElement !== active;
}
