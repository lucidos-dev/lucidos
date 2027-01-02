import { useEffect, useState } from 'preact/hooks';
import { fetchMediaShape, type MediaShape } from '../../api/client/apps';
import { toFailed, type App, type Loadable, type WidgetSize } from '../../store/types';
import { rememberWidgetSize } from '../../store/widgetSizeSuggestions';
import type { WidgetParams } from '../../utils/widgetParams';
import { workspaceMap } from '../../store/workspaceState';
import { runTimeout } from '../../store/workspaceRun';

const pending = workspaceMap<string, Promise<Loadable<MediaShape | null>>>();
const SHAPE_TIMEOUT_MS = 1500;

function readShape(path: string) {
  const existing = pending.get(path);
  if (existing) return existing;
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout>;
  const timeout = new Promise<Loadable<MediaShape | null>>(resolve => {
    timer = runTimeout(() => {
      resolve({ status: 'loaded', data: null });
      controller.abort();
    }, SHAPE_TIMEOUT_MS);
  });
  const fetchShape = fetchMediaShape(path, controller.signal)
    .then((data): Loadable<MediaShape | null> => ({ status: 'loaded', data }))
    .catch(toFailed<MediaShape | null>);
  const request = Promise.race([fetchShape, timeout])
    .finally(() => {
      clearTimeout(timer);
      pending.delete(path);
    });
  pending.set(path, request);
  return request;
}

function workspaceClip(app: App, params?: WidgetParams) {
  for (const [name, param] of Object.entries(app.params ?? {})) {
    const value = params?.[name];
    if (param.media !== 'video' || typeof value !== 'string') continue;
    const path = value.trim();
    if (path && !/^(?:[a-z][a-z0-9+.-]*:|[/\\])/i.test(path)) return path;
  }
}

export function useVideoSize(instance: string, app: App | undefined, params?: WidgetParams) {
  const path = app && workspaceClip(app, params);
  const [result, setResult] = useState<{ path: string; size?: WidgetSize }>();
  const resolved = result && result.path === path;
  const fallback = app?.sizes?.[0];
  const tall = app?.sizes?.includes('tall');
  useEffect(() => {
    if (!path || resolved) return;
    let active = true;
    void readShape(path).then(value => {
      if (!active) return;
      const data = value.status === 'loaded' ? value.data : null;
      const size = data ? (tall && data.height > data.width ? 'tall' : fallback) : undefined;
      setResult({ path, size });
      if (size) rememberWidgetSize(instance, size);
    });
    return () => { active = false; };
  }, [path, resolved, instance, fallback, tall]);
  const size = resolved && result.size && app?.sizes?.includes(result.size) ? result.size : undefined;
  return { waiting: !!path && !resolved, size };
}
