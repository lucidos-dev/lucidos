const APP_ID_RE = /^[a-zA-Z0-9_-]+$/;

export function parseStandaloneAppId(pathname: string, basePath: string): string | null {
  const prefix = basePath ? `${basePath}/app/` : '/app/';
  if (!pathname.startsWith(prefix)) return null;
  const rest = pathname.slice(prefix.length);
  if (!rest.endsWith('/')) return null;
  const appId = rest.slice(0, -1);
  if (!appId || appId.includes('/') || !APP_ID_RE.test(appId)) return null;
  return appId;
}
