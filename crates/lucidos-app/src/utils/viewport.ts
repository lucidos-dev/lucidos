import { PHONE_LAYOUT_QUERY, hasCoarsePointer, viewportGetsPhoneLayout } from './layoutMedia';
import { pageSetup, pageSignal } from '../store/workspaceState';

export { hasCoarsePointer };

export const isMobile = (): boolean => viewportGetsPhoneLayout();

export const isTouchDevice = (): boolean =>
  'ontouchstart' in window || navigator.maxTouchPoints > 0;

export const isMobileOrTouch = (): boolean =>
  isMobile() || ('ontouchstart' in window && navigator.maxTouchPoints > 0);

export const viewportIsMobile = pageSignal(isMobile());

const syncViewportIsMobile = () => {
  const next = isMobile();
  if (next !== viewportIsMobile.peek()) viewportIsMobile.value = next;
};

pageSetup(() => window.addEventListener('resize', syncViewportIsMobile));
pageSetup(() => window.addEventListener('orientationchange', syncViewportIsMobile));
pageSetup(() => window.addEventListener('pageshow', syncViewportIsMobile));
pageSetup(() => {
  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') syncViewportIsMobile();
    });
  }
});
pageSetup(() => window.visualViewport?.addEventListener('resize', syncViewportIsMobile));
pageSetup(() => window.matchMedia?.(PHONE_LAYOUT_QUERY).addEventListener?.('change', syncViewportIsMobile));

export { isEventInViewport as isInViewport, isReplyEndInViewport, lastExchangeOf } from '../components/chat/scrollStateHandle';
