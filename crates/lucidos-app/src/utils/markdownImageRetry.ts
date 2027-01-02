import { MAX_ATTEMPTS, isRetryableImageSrc, retryDelayMs, retrySrc } from './imageRetry';
import { IMAGE_WRAPPER_CLASS } from './markdownImageFallback';
import { workspaceState } from '../store/workspaceState';
import { runTimeout } from '../store/workspaceRun';


export const IMAGE_RETRYING_ATTR = 'data-image-retrying';

const RETRY_SURFACE_SELECTOR = '.markdown-content, .question-body';

interface Retry {
  base: string;
  attempt: number;
  timer: number | null;
}

const retries = workspaceState(() => new WeakMap<HTMLImageElement, Retry>());

function markdownImage(target: EventTarget | null): HTMLImageElement | null {
  if (!(target instanceof HTMLImageElement)) return null;
  if (!target.parentElement?.classList.contains(IMAGE_WRAPPER_CLASS)) return null;
  return target.closest(RETRY_SURFACE_SELECTOR) ? target : null;
}

function retryFor(img: HTMLImageElement): Retry | null {
  const existing = retries.current.get(img);
  if (existing) return existing;
  const base = img.getAttribute('src');
  if (base === null || !isRetryableImageSrc(base)) return null;
  const fresh: Retry = { base, attempt: 0, timer: null };
  retries.current.set(img, fresh);
  return fresh;
}

function onImageError(event: Event): void {
  const img = markdownImage(event.target);
  if (!img) return;
  const retry = retryFor(img);
  if (!retry) {
    img.removeAttribute(IMAGE_RETRYING_ATTR);
    return;
  }
  if (retry.attempt >= MAX_ATTEMPTS) {
    img.removeAttribute(IMAGE_RETRYING_ATTR);
    return;
  }
  if (retry.timer !== null) return;
  img.setAttribute(IMAGE_RETRYING_ATTR, '');
  retry.timer = runTimeout(() => {
    retry.timer = null;
    if (!img.isConnected) return;
    retry.attempt += 1;
    img.src = retrySrc(retry.base, retry.attempt);
  }, retryDelayMs(retry.attempt));
}

function onImageLoad(event: Event): void {
  const img = event.target;
  if (!(img instanceof HTMLImageElement)) return;
  img.removeAttribute(IMAGE_RETRYING_ATTR);
  const retry = retries.current.get(img);
  if (!retry || retry.timer === null) return;
  clearTimeout(retry.timer);
  retry.timer = null;
}

export function installMarkdownImageRetry(): () => void {
  document.addEventListener('error', onImageError, { capture: true });
  document.addEventListener('load', onImageLoad, { capture: true });
  return () => {
    document.removeEventListener('error', onImageError, { capture: true } as EventListenerOptions);
    document.removeEventListener('load', onImageLoad, { capture: true } as EventListenerOptions);
  };
}
