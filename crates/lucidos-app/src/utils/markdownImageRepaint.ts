import { IMAGE_WRAPPER_CLASS } from './markdownImageFallback';
import { isWebKit } from './platform';
import { createRepaintThrottle, forceWebKitRepaint, type RepaintThrottle } from './webkitRepaint';

const IMAGE_WRAPPER_SELECTOR = [
  `.${IMAGE_WRAPPER_CLASS}`,
  '.plugin-detail-shot',
  '.image-loading-frame',
  '.image-popup-slide',
  '.image-preview-item',
  '.user-images',
  '.generated-image',
].join(', ');
const SCROLL_HOST_SELECTOR = '.plugin-detail-strip, .thread-content, .content-pane-body';
const OUTER_SCROLL_HOST_SELECTOR = '.thread-content, .content-pane-body';
const IMAGE_LOAD_REPAINT_THROTTLE_MS = 200;

export function installMarkdownImageRepaint(): () => void {
  if (!isWebKit()) return () => {};

  let disposed = false;
  const hostThrottles = new WeakMap<HTMLElement, RepaintThrottle>();
  const activeThrottles = new Set<RepaintThrottle>();

  const repaintHost = (host: HTMLElement) => {
    let gate = hostThrottles.get(host);
    if (!gate) {
      gate = createRepaintThrottle(IMAGE_LOAD_REPAINT_THROTTLE_MS);
      hostThrottles.set(host, gate);
      activeThrottles.add(gate);
    }
    gate.request(performance.now(), () => {
      if (!disposed && host.isConnected) forceWebKitRepaint(host);
    });
  };

  const repaintLoadedImage = (wrapper: HTMLElement) => {
    if (disposed || !wrapper.isConnected) return;
    forceWebKitRepaint(wrapper);
    const host = wrapper.closest<HTMLElement>(SCROLL_HOST_SELECTOR);
    if (host) {
      repaintHost(host);
      const outer = host.parentElement?.closest<HTMLElement>(OUTER_SCROLL_HOST_SELECTOR);
      if (outer && outer !== host) repaintHost(outer);
    }
  };

  const onLoad = (event: Event) => {
    const target = event.target;
    if (!(target instanceof HTMLImageElement)) return;
    const wrapper = target.closest<HTMLElement>(IMAGE_WRAPPER_SELECTOR);
    if (!wrapper) return;

    if (typeof target.decode === 'function') {
      void target.decode().catch(() => undefined).finally(() => repaintLoadedImage(wrapper));
    } else {
      repaintLoadedImage(wrapper);
    }
  };

  document.addEventListener('load', onLoad, true);
  return () => {
    disposed = true;
    document.removeEventListener('load', onLoad, true);
    for (const gate of activeThrottles) gate.cancel();
    activeThrottles.clear();
  };
}
