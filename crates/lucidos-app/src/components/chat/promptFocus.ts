import { isElementVisible } from '../../utils/elementVisibility';
import { isInteractiveTarget } from '../../utils/dom';
import type { RevealBarsDetail } from '../../hooks/useHideOnScroll';
import { rungFoldOpenRequest } from './controlMenuRequests';
import { pageState } from '../../store/workspaceState';

export function activePromptInput(): HTMLElement | null {
  const el = document.activeElement as HTMLElement | null;
  return el?.dataset?.role === 'prompt-input' ? el : null;
}

const MEDIA_SELECTOR = 'img, video, canvas';

function holdsOwnContent(el: Element): boolean {
  return el.matches(MEDIA_SELECTOR)
    || Array.from(el.childNodes).some(node => node.nodeType === Node.TEXT_NODE && node.textContent?.trim());
}

export function keepFocusOnBarePress(e: MouseEvent): void {
  const { target, currentTarget } = e;
  const prompt = activePromptInput();
  if (!prompt || !(currentTarget instanceof Element) || !currentTarget.contains(prompt)) return;
  if (!(target instanceof Element) || isInteractiveTarget(target) || holdsOwnContent(target)) return;
  e.preventDefault();
}

export function isComposeFocusedHere(threadId: string): boolean {
  return activePromptInput()?.dataset.threadId === threadId;
}

export function getVisiblePromptInput(): HTMLElement | null {
  const els = document.querySelectorAll<HTMLElement>('[data-role="prompt-input"]');
  for (const el of els) {
    if (isElementVisible(el)) return el;
  }
  return els.length > 0 ? els[els.length - 1] : null;
}

export function openAgentMenu(): void {
  for (const button of document.querySelectorAll<HTMLElement>('.prompt-actions-row .rung-trigger')) {
    if (isElementVisible(button)) {
      button.click();
      return;
    }
  }
  const more = visibleMoreTrigger();
  if (more) rungFoldOpenRequest.value = more;
}

export function visibleMoreTrigger(): HTMLElement | null {
  for (const more of document.querySelectorAll<HTMLElement>('.prompt-actions-row [data-fold-key=""]')) {
    if (isElementVisible(more)) return more;
  }
  return null;
}

export function focusPromptNow(): void {
  const el = getVisiblePromptInput();
  if (!el) return;
  document.dispatchEvent(new CustomEvent<RevealBarsDetail>('reveal-mobile-bars', { detail: { instant: true } }));
  el.focus({ preventScroll: true });
}

export function blurPromptInputIfFocused(): void {
  activePromptInput()?.blur();
}

const actionBtnBlurInstalled = pageState(false);
export function installActionBtnBlurListener(): void {
  if (actionBtnBlurInstalled.current) return;
  actionBtnBlurInstalled.current = true;
  document.addEventListener('click', (e) => {
    const target = e.target as HTMLElement | null;
    if (!target?.closest('.action-btn')) return;
    blurPromptInputIfFocused();
  });
}
