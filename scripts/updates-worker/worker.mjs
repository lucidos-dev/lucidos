const CACHE_CONTROL = 'public, max-age=300';

const ROUTES = new Map([
  ['/coding-agents/verdicts.json', { bucket: 'VERDICTS_BUCKET', key: 'verdicts.json', contentType: 'application/json; charset=utf-8' }],
  ['/coding-agents/verdicts.json.minisig', { bucket: 'VERDICTS_BUCKET', key: 'verdicts.json.minisig', contentType: 'text/plain; charset=utf-8' }],
  ['/lucidos/stable/latest.json', { bucket: 'RELEASES_BUCKET', key: 'stable/latest.json', contentType: 'application/json; charset=utf-8' }],
  ['/lucidos/beta/latest.json', { bucket: 'RELEASES_BUCKET', key: 'beta/latest.json', contentType: 'application/json; charset=utf-8' }],
  ['/lucidos/nightly/latest.json', { bucket: 'RELEASES_BUCKET', key: 'nightly/latest.json', contentType: 'application/json; charset=utf-8' }],
]);

export function resolveRoute(pathname) {
  return ROUTES.get(pathname) ?? null;
}

export default {
  async fetch(request, env) {
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      return new Response('Method Not Allowed', {
        status: 405,
        headers: { Allow: 'GET, HEAD', 'Cache-Control': 'no-store' },
      });
    }

    const url = new URL(request.url);
    const route = resolveRoute(url.pathname);
    if (!route) {
      return new Response('Not Found', {
        status: 404,
        headers: { 'Cache-Control': 'no-store' },
      });
    }

    const bucket = env?.[route.bucket];
    if (!bucket) {
      return new Response('Not Found', {
        status: 404,
        headers: { 'Cache-Control': 'no-store' },
      });
    }

    const object = request.method === 'HEAD'
      ? await bucket.head(route.key)
      : await bucket.get(route.key);
    if (!object) {
      return new Response('Not Found', {
        status: 404,
        headers: { 'Cache-Control': 'no-store' },
      });
    }

    const headers = new Headers({
      'Content-Type': route.contentType,
      'Cache-Control': CACHE_CONTROL,
      'X-Content-Type-Options': 'nosniff',
    });
    if (object.httpEtag) {
      headers.set('ETag', object.httpEtag);
    }
    if (typeof object.size === 'number') {
      headers.set('Content-Length', String(object.size));
    }

    return new Response(request.method === 'HEAD' ? null : object.body, {
      status: 200,
      headers,
    });
  },
};
