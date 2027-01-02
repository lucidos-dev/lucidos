import assert from 'node:assert/strict';
import test from 'node:test';
import worker from './worker.mjs';

function makeBucket(entries) {
  const calls = [];
  const lookup = (method, key) => {
    calls.push({ method, key });
    const value = entries[key];
    if (value === undefined) return null;
    const bytes = new TextEncoder().encode(value);
    return {
      body: bytes,
      size: bytes.byteLength,
      httpEtag: `"etag-${key}"`,
    };
  };
  return {
    calls,
    async get(key) {
      return lookup('get', key);
    },
    async head(key) {
      const hit = lookup('head', key);
      return hit ? { size: hit.size, httpEtag: hit.httpEtag } : null;
    },
  };
}

test('serves coding-agents verdicts and signature with cache and content headers', async () => {
  const verdicts = makeBucket({
    'verdicts.json': '{"schema":1}',
    'verdicts.json.minisig': 'untrusted comment: sig\n',
  });
  const releases = makeBucket({ 'beta/latest.json': '{"version":"0.40.0"}' });
  const env = { VERDICTS_BUCKET: verdicts, RELEASES_BUCKET: releases };

  const jsonRes = await worker.fetch(new Request('https://updates.lucidos.dev/coding-agents/verdicts.json'), env);
  assert.equal(jsonRes.status, 200);
  assert.equal(jsonRes.headers.get('content-type'), 'application/json; charset=utf-8');
  assert.equal(jsonRes.headers.get('cache-control'), 'public, max-age=300');
  assert.equal(jsonRes.headers.get('x-content-type-options'), 'nosniff');
  assert.equal(jsonRes.headers.get('etag'), '"etag-verdicts.json"');
  assert.equal(await jsonRes.text(), '{"schema":1}');

  const sigHead = await worker.fetch(
    new Request('https://updates.lucidos.dev/coding-agents/verdicts.json.minisig', { method: 'HEAD' }),
    env,
  );
  assert.equal(sigHead.status, 200);
  assert.equal(sigHead.headers.get('content-type'), 'text/plain; charset=utf-8');
  assert.equal(await sigHead.text(), '');
  assert.deepEqual(verdicts.calls, [
    { method: 'get', key: 'verdicts.json' },
    { method: 'head', key: 'verdicts.json.minisig' },
  ]);
  assert.deepEqual(releases.calls, []);
});

test('isolates /lucidos/* and /coding-agents/* buckets and returns 404 when unbound', async () => {
  const verdicts = makeBucket({ 'verdicts.json': '{}' });
  const res = await worker.fetch(
    new Request('https://updates.lucidos.dev/lucidos/beta/latest.json'),
    { VERDICTS_BUCKET: verdicts },
  );
  assert.equal(res.status, 404);
  assert.deepEqual(verdicts.calls, []);

  const releases = makeBucket({ 'beta/latest.json': '{"version":"0.40.0"}' });
  const ok = await worker.fetch(
    new Request('https://updates.lucidos.dev/lucidos/beta/latest.json'),
    { VERDICTS_BUCKET: verdicts, RELEASES_BUCKET: releases },
  );
  assert.equal(ok.status, 200);
  assert.equal(await ok.text(), '{"version":"0.40.0"}');
  assert.deepEqual(verdicts.calls, []);
});

test('refuses non-read methods and unknown or traversal paths', async () => {
  const env = { VERDICTS_BUCKET: makeBucket({ 'verdicts.json': '{}' }) };
  for (const method of ['POST', 'PUT', 'DELETE', 'PATCH']) {
    const res = await worker.fetch(
      new Request('https://updates.lucidos.dev/coding-agents/verdicts.json', { method }),
      env,
    );
    assert.equal(res.status, 405);
    assert.equal(res.headers.get('allow'), 'GET, HEAD');
  }
  for (const path of [
    '/',
    '/coding-agents/',
    '/coding-agents/other.json',
    '/coding-agents/../lucidos/beta/latest.json',
    '/beta/latest.json',
  ]) {
    const res = await worker.fetch(new Request(`https://updates.lucidos.dev${path}`), env);
    assert.equal(res.status, 404, path);
  }
});
