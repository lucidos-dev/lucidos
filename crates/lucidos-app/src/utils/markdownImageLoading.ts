import { LOADER_MIN_VISIBLE_MS, SPINNER_DELAY_MS } from './loadingTiming';
import { IMAGE_FAILED_ATTR, IMAGE_WRAPPER_CLASS } from './markdownImageFallback';
import { IMAGE_RETRYING_ATTR } from './markdownImageRetry';
import { runTimeout } from '../store/workspaceRun';

export const IMAGE_LOADING_ATTR = 'data-image-loading';

function isPendingImage(img: HTMLImageElement): boolean {
  if (img.hasAttribute(IMAGE_FAILED_ATTR)) return false;
  if (!img.getAttribute('src')) return false;
  return !img.complete || img.naturalWidth === 0;
}

export function installMarkdownImageLoading(): () => void {
  const delayTimers = new WeakMap<HTMLImageElement, number>();
  const holdTimers = new WeakMap<HTMLImageElement, number>();
  const shownAt = new WeakMap<HTMLImageElement, number>();
  const activeTimers = new Set<number>();

  const cancelTimer = (map: WeakMap<HTMLImageElement, number>, img: HTMLImageElement) => {
    const timer = map.get(img);
    if (timer !== undefined) {
      clearTimeout(timer);
      map.delete(img);
      activeTimers.delete(timer);
    }
  };

  const clearPendingNow = (img: HTMLImageElement) => {
    cancelTimer(delayTimers, img);
    cancelTimer(holdTimers, img);
    shownAt.delete(img);
    const wrapper = img.parentElement;
    if (wrapper?.classList.contains(IMAGE_WRAPPER_CLASS)) {
      wrapper.removeAttribute(IMAGE_LOADING_ATTR);
    }
  };

  const finishPending = (img: HTMLImageElement) => {
    cancelTimer(delayTimers, img);
    const started = shownAt.get(img);
    if (started === undefined) {
      clearPendingNow(img);
      return;
    }
    const remaining = LOADER_MIN_VISIBLE_MS - (Date.now() - started);
    if (remaining <= 0) {
      clearPendingNow(img);
      return;
    }
    cancelTimer(holdTimers, img);
    const timer = runTimeout(() => {
      holdTimers.delete(img);
      activeTimers.delete(timer);
      clearPendingNow(img);
    }, remaining);
    holdTimers.set(img, timer);
    activeTimers.add(timer);
  };

  const trackImage = (img: HTMLImageElement) => {
    const wrapper = img.parentElement;
    if (!wrapper?.classList.contains(IMAGE_WRAPPER_CLASS)) return;
    if (!isPendingImage(img)) {
      clearPendingNow(img);
      return;
    }
    cancelTimer(holdTimers, img);
    if (delayTimers.has(img) || wrapper.hasAttribute(IMAGE_LOADING_ATTR)) return;
    const timer = runTimeout(() => {
      delayTimers.delete(img);
      activeTimers.delete(timer);
      if (!img.isConnected || !isPendingImage(img)) return;
      shownAt.set(img, Date.now());
      wrapper.setAttribute(IMAGE_LOADING_ATTR, '');
    }, SPINNER_DELAY_MS);
    delayTimers.set(img, timer);
    activeTimers.add(timer);
  };

  const scanNode = (node: Node) => {
    if (node instanceof HTMLImageElement) {
      trackImage(node);
      return;
    }
    if (!(node instanceof Element)) return;
    if (node.classList.contains(IMAGE_WRAPPER_CLASS)) {
      const img = node.querySelector(':scope > img');
      if (img instanceof HTMLImageElement) trackImage(img);
      return;
    }
    for (const img of node.querySelectorAll(`.${IMAGE_WRAPPER_CLASS} > img`)) {
      if (img instanceof HTMLImageElement) trackImage(img);
    }
  };

  const onLoad = (event: Event) => {
    const img = event.target;
    if (img instanceof HTMLImageElement) finishPending(img);
  };

  const onError = (event: Event) => {
    const img = event.target;
    if (!(img instanceof HTMLImageElement)) return;
    if (img.hasAttribute(IMAGE_RETRYING_ATTR)) {
      trackImage(img);
      return;
    }
    clearPendingNow(img);
  };

  scanNode(document.body);

  const observer = new MutationObserver((records) => {
    for (const record of records) {
      for (const added of record.addedNodes) scanNode(added);
    }
  });
  observer.observe(document.body, { childList: true, subtree: true });

  document.addEventListener('load', onLoad, { capture: true });
  document.addEventListener('error', onError, { capture: true });

  return () => {
    observer.disconnect();
    document.removeEventListener('load', onLoad, { capture: true } as EventListenerOptions);
    document.removeEventListener('error', onError, { capture: true } as EventListenerOptions);
    for (const timer of activeTimers) clearTimeout(timer);
    activeTimers.clear();
  };
}
