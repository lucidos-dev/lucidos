import { isWidgetParams, WIDGET_PARAMS_QUERY } from '@lucidos/sdk';
import { canonicalWidgetParams, hasWidgetParams, type WidgetParams } from '../../utils/widgetParams';

export interface AppLanding {
  appId: string;
  fragment?: string;
  previewThreadId?: string;
  params?: WidgetParams;
}

export function appLandingHash({ appId, fragment, previewThreadId, params }: AppLanding): string {
  const hash = new URLSearchParams({ app: appId });
  if (fragment) hash.set('fragment', fragment);
  if (previewThreadId) hash.set('thread_id', previewThreadId);
  if (hasWidgetParams(params)) hash.set(WIDGET_PARAMS_QUERY, canonicalWidgetParams(params));
  return `#${hash}`;
}

function landing(appId: string, fields: URLSearchParams, fragment?: string): AppLanding {
  const previewThreadId = fields.get('thread_id') || undefined;
  let params: WidgetParams | undefined;
  const raw = fields.get(WIDGET_PARAMS_QUERY);
  if (raw !== null) {
    try {
      const value: unknown = JSON.parse(raw);
      if (isWidgetParams(value)) params = value;
    } catch {
      params = undefined;
    }
  }
  return { appId, fragment, previewThreadId, params };
}

export function parseAppLandingHash(hash: string): AppLanding | null {
  if (!hash.startsWith('#app=')) return null;
  const fields = new URLSearchParams(hash.slice(1));
  const appId = fields.get('app');
  return appId ? landing(appId, fields, fields.get('fragment') || undefined) : null;
}
