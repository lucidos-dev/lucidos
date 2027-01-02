
import { IMAGE_RETRYING_ATTR } from './markdownImageRetry';
import { workspaceState } from '../store/workspaceState';

export const IMAGE_UNAVAILABLE_CLASS = 'markdown-image-unavailable';
export const IMAGE_FAILED_ATTR = 'data-load-failed';
export const IMAGE_WRAPPER_CLASS = 'image-scroll-wrapper';

const IN_MEMORY_SRC = /^(data|blob):/i;

const notices = workspaceState(() => new WeakMap<HTMLImageElement, HTMLElement>());

function buildNotice(img: HTMLImageElement): HTMLElement {
  const doc = img.ownerDocument;
  const notice = doc.createElement('span');
  notice.className = IMAGE_UNAVAILABLE_CLASS;
  const alt = img.getAttribute('alt')?.trim();
  notice.append(alt ? `Image not available: ${alt}` : 'Image not available');
  const src = img.getAttribute('src') ?? '';
  if (src && !IN_MEMORY_SRC.test(src)) {
    const source = doc.createElement('code');
    source.textContent = src;
    notice.append(' ', source);
  }
  return notice;
}

export function markImageUnavailable(img: HTMLImageElement): void {
  img.after(buildNotice(img));
  img.setAttribute(IMAGE_FAILED_ATTR, '');
  img.removeAttribute('src');
}

function onImageError(event: Event): void {
  const img = event.target;
  if (!(img instanceof HTMLImageElement)) return;
  if (!img.parentElement?.classList.contains(IMAGE_WRAPPER_CLASS)) return;
  if (img.hasAttribute(IMAGE_RETRYING_ATTR)) return;
  if (notices.current.has(img)) return;
  const notice = buildNotice(img);
  notices.current.set(img, notice);
  img.setAttribute(IMAGE_FAILED_ATTR, '');
  img.after(notice);
}

function onImageLoad(event: Event): void {
  const img = event.target;
  if (!(img instanceof HTMLImageElement)) return;
  const notice = notices.current.get(img);
  if (!notice) return;
  notices.current.delete(img);
  notice.remove();
  img.removeAttribute(IMAGE_FAILED_ATTR);
}

export function installMarkdownImageFallback(): () => void {
  document.addEventListener('error', onImageError, { capture: true });
  document.addEventListener('load', onImageLoad, { capture: true });
  return () => {
    document.removeEventListener('error', onImageError, { capture: true } as EventListenerOptions);
    document.removeEventListener('load', onImageLoad, { capture: true } as EventListenerOptions);
  };
}
