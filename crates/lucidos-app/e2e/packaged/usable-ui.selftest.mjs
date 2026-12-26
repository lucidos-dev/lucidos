import { chromium } from '@playwright/test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { checkUsableUi, openContext, refusedResponses } from './usable-ui.mjs';

const SHELL = `<!DOCTYPE html><html><head><base href="/~/">
<link rel="stylesheet" href="assets/app.css"><link rel="icon" href="favicon.svg">
<link rel="manifest" href="manifest.json">
<script>addEventListener('error', e => { if (e.target && e.target.tagName === 'SCRIPT')
document.body.innerHTML = '<p>Tap to retry</p>'; }, true);</script>
<script type="module" src="assets/app.js"></script></head><body></body></html>`;

const RENDERS = `document.body.innerHTML = '<h1>Pair this device</h1>';`;
const MANIFEST = JSON.stringify({ name: 'Fixture', icons: [{ src: 'favicon.svg' }] });

const FIXTURES = {
  'falls-back-to-html': { refuse: false, script: RENDERS, missing: ['/~/assets/app.css', '/~/favicon.svg'] },
  'refuses-assets': { refuse: true, script: RENDERS },
  'renders-nothing': { refuse: false, script: '' },
  usable: { refuse: false, script: RENDERS },
};

function serve(fixture) {
  const server = createServer((request, response) => {
    const path = new URL(request.url, 'http://fixture').pathname;
    if (path === '/~/') return response.writeHead(200, { 'content-type': 'text/html' }).end(SHELL);
    if (fixture.refuse) return response.writeHead(403).end('unavailable in disposable mode');
    if (fixture.missing?.includes(path)) return response.writeHead(200, { 'content-type': 'text/html' }).end(SHELL);
    const bodies = {
      '/~/assets/app.js': ['text/javascript', fixture.script],
      '/~/assets/app.css': ['text/css', 'body{}'],
      '/~/favicon.svg': ['image/svg+xml', '<svg xmlns="http://www.w3.org/2000/svg"/>'],
      '/~/manifest.json': ['application/manifest+json', MANIFEST],
    };
    const body = bodies[path];
    if (!body) return response.writeHead(404).end();
    response.writeHead(200, { 'content-type': body[0] }).end(body[1]);
  });
  return new Promise(resolve => server.listen(0, '127.0.0.1', () => resolve(server)));
}

const browser = await chromium.launch({ headless: true });
const results = {};
try {
  for (const [name, fixture] of Object.entries(FIXTURES)) {
    const server = await serve(fixture);
    const origin = `http://127.0.0.1:${server.address().port}`;
    const { context, traffic } = await openContext(browser, 'desktop-chromium', origin);
    const result = await checkUsableUi(await context.newPage(), { origin, expect: 'pair-desktop', timeoutMs: 3_000 });
    result.refused = refusedResponses(traffic);
    results[name] = result;
    await context.close();
    server.close();
  }
} finally {
  await browser.close();
}

const refused = results['refuses-assets'];
assert.equal(refused.ok, false);
assert.ok(refused.failures.some(f => f.includes('/~/assets/app.js answered 403 unavailable in disposable mode')), refused.failures);
assert.ok(refused.failures.some(f => f.startsWith('manifest /~/manifest.json answered 403')), refused.failures);
assert.ok(refused.failures.includes('page shows "Tap to retry"'), refused.failures);
assert.ok(refused.failures.includes('expected pair-desktop controls never rendered'), refused.failures);
assert.ok(refused.refused.length > 0);
const fallback = results['falls-back-to-html'];
assert.equal(fallback.ok, false);
assert.deepEqual(fallback.failures.sort(), [
  'manifest icon /~/favicon.svg answered the HTML entry',
  'referenced /~/assets/app.css answered the HTML entry',
  'referenced /~/favicon.svg answered the HTML entry',
]);
assert.equal(results['renders-nothing'].ok, false);
assert.deepEqual(results['renders-nothing'].failures, ['expected pair-desktop controls never rendered']);
assert.equal(results.usable.ok, true, results.usable.failures.join('\n'));
assert.deepEqual(results.usable.refused, []);
console.log('usable-ui self-test passed: refused assets, HTML fallbacks and an unrendered UI fail, a usable UI passes');
