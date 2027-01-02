import { updatePanelUrl } from '../../store/actions/artifacts';
import { useEffect, useRef, useCallback } from 'preact/hooks';
import { isTauri } from '../../utils/platform';
import { invoke, listen } from '../../utils/tauri';
import { panelUrl, panelTitle, webviewInitialUrl, showToast } from '../../store/store';
import { isMainFrameUrl } from '../../utils/urlFilter';
import { errorDetail } from '../../utils/errorDetail';
import { viewportIsMobile } from '../../utils/viewport';
import { IframeTabExit } from '../shared/IframeTabExit';
import { runTimeout } from '../../store/workspaceRun';

interface Props {
  url: string;
  layout: 'desktop' | 'mobile';
}

function panelRect(el: HTMLElement) {
  const rect = el.getBoundingClientRect();
  return { x: rect.left, y: rect.top, width: rect.width, height: rect.height };
}

export function UrlPreviewInline({ url, layout }: Props) {
  const isActiveLayout = layout === (viewportIsMobile.value ? 'mobile' : 'desktop');
  const containerRef = useRef<HTMLDivElement>(null);
  const webviewCreated = useRef(false);
  const currentWebviewUrl = useRef(url);
  const initialUrlCaptured = useRef(false);

  const createWebview = useCallback(async (targetUrl: string) => {
    const el = containerRef.current;
    if (!el) return;
    try {
      await invoke('create_panel_webview', {
        url: targetUrl,
        rect: panelRect(el),
        viewportHeight: window.innerHeight,
      });
      webviewCreated.current = true;
      currentWebviewUrl.current = targetUrl;
    } catch (e) {
      showToast(`Failed to open preview: ${errorDetail(e)}`, 'error');
    }
  }, []);

  const updateBounds = useCallback(async () => {
    const el = containerRef.current;
    if (!el || !webviewCreated.current) return;
    try {
      await invoke('set_panel_webview_bounds', {
        rect: panelRect(el),
        viewportHeight: window.innerHeight,
      });
    } catch {  }
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    if (!isActiveLayout) return;

    initialUrlCaptured.current = false;

    if (url !== currentWebviewUrl.current) {
      if (webviewCreated.current) {
        invoke('navigate_panel_webview', { url }).then(() => {
          currentWebviewUrl.current = url;
        }).catch(() => {
          void createWebview(url);
        });
      } else {
        void createWebview(url);
      }
    } else if (!webviewCreated.current) {
      void createWebview(url);
    }
  }, [url, createWebview, isActiveLayout]);

  useEffect(() => {
    if (!isTauri()) return;
    if (!isActiveLayout) return;

    let cleaned = false;
    let unlistenUrl: (() => void) | null = null;
    listen<string>('panel-url-changed', (e) => {
      const newUrl = e.payload;
      if (!newUrl || !isMainFrameUrl(newUrl)) return;

      if (!initialUrlCaptured.current) {
        initialUrlCaptured.current = true;
        webviewInitialUrl.value = newUrl;
      }

      if (newUrl !== panelUrl.value) {
        currentWebviewUrl.current = newUrl;
        updatePanelUrl(newUrl);
      }
    }).then((fn) => {
      if (cleaned) { fn(); return; }
      unlistenUrl = fn;
    }).catch((err) => {
      showToast(`Failed to listen for URL changes: ${errorDetail(err)}`, 'error');
    });

    let unlistenTitle: (() => void) | null = null;
    listen<string>('panel-title-changed', (e) => {
      const title = e.payload;
      if (title !== panelTitle.value) {
        panelTitle.value = title || null;
      }
    }).then((fn) => {
      if (cleaned) { fn(); return; }
      unlistenTitle = fn;
    }).catch((err) => {
      showToast(`Failed to listen for title changes: ${errorDetail(err)}`, 'error');
    });

    const el = containerRef.current;
    let observer: ResizeObserver | null = null;
    let resizeTimer: ReturnType<typeof setTimeout> | null = null;
    const onResize = () => {
      if (resizeTimer) clearTimeout(resizeTimer);
      resizeTimer = runTimeout(updateBounds, 16);
    };
    if (el) {
      observer = new ResizeObserver(onResize);
      observer.observe(el);
    }
    window.addEventListener('resize', onResize);

    return () => {
      cleaned = true;
      if (unlistenUrl) unlistenUrl();
      if (unlistenTitle) unlistenTitle();
      if (observer) observer.disconnect();
      window.removeEventListener('resize', onResize);
      if (resizeTimer) clearTimeout(resizeTimer);
      invoke('close_panel_webview').catch(() => {});
      webviewCreated.current = false;
      currentWebviewUrl.current = '';
      panelTitle.value = null;
    };
  }, [isActiveLayout, updateBounds]);

  if (!isActiveLayout) return null;

  if (!isTauri()) {
    return (
      <div class="url-preview-inline content-view-full-bleed">
        <iframe
          src={url}
          class="url-preview-frame"
          sandbox="allow-scripts allow-same-origin allow-forms allow-popups"
          referrerpolicy="no-referrer"
        />
        <IframeTabExit />
      </div>
    );
  }

  return (
    <div class="url-preview-inline content-view-full-bleed">
      <div ref={containerRef} class="url-preview-frame" />
    </div>
  );
}
