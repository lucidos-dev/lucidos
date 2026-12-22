import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { request } from 'node:https';
import { join } from 'node:path';
import { test, expect } from '@playwright/test';

const worker = `
self.addEventListener('fetch', event => {
  if (event.request.mode === 'navigate') {
    event.respondWith(fetch(event.request, { cache: 'no-cache' }));
  }
});
`;

test('an unpaired document reaches pairing with and without a legacy worker', async ({ page, request: gatewayApi }) => {
  test.skip(process.env.LUCIDOS_E2E_GATEWAY !== 'own', 'needs the disposable e2e gateway');
  const { LUCIDOS_GATEWAY_PORT: port, LUCIDOS_WORKSPACE_ID: slug } = process.env;
  if (!port || !slug) throw new Error('The disposable gateway did not publish its workspace identity');
  const gateway = `https://127.0.0.1:${port}`;
  const workspace = `/${slug}/`;
  const deepLink = `${workspace}threads/example`;

  for (const path of ['/', workspace, deepLink, '/~/']) {
    await page.goto(gateway + path);
    await expect(page.getByRole('heading', { name: 'Pair this device' })).toBeVisible();
  }

  const privateDir = process.env.LUCIDOS_PRIVATE_DIR;
  if (!privateDir) throw new Error('The disposable gateway requires a private directory');
  const ca = readFileSync(join(privateDir, '..', 'loopback-ca.pem'));
  const localHeaders = { 'x-lucidos-local-token': readFileSync(join(privateDir, 'local-token'), 'utf8').trim() };
  const auth = '/~/api/v1/auth';
  const proxy = createServer((req, res) => {
    if (req.url === '/worker-fixture') {
      res.writeHead(200, { 'content-type': 'text/html' }).end('<!doctype html><title>Worker fixture</title>');
      return;
    }
    if (req.url === '/legacy-worker.js') {
      res.writeHead(200, { 'content-type': 'text/javascript' }).end(worker);
      return;
    }
    const upstream = request(gateway + req.url, { method: req.method, headers: req.headers, ca }, response => {
      res.writeHead(response.statusCode!, response.headers);
      response.on('error', error => res.destroy(error));
      response.pipe(res);
    });
    upstream.on('error', error => {
      if (res.headersSent) res.destroy(error);
      else res.writeHead(502).end();
    });
    req.pipe(upstream);
  });

  try {
    await new Promise<void>((resolve, reject) => {
      proxy.once('error', reject);
      proxy.listen(0, '127.0.0.1', resolve);
    });
    const address = proxy.address();
    if (!address || typeof address === 'string') throw new Error('Expected a TCP address');
    const origin = `http://127.0.0.1:${address.port}`;
    await page.goto(origin + '/worker-fixture');
    await page.evaluate(async () => {
      await navigator.serviceWorker.register('/legacy-worker.js');
      await navigator.serviceWorker.ready;
    });

    const mint = await gatewayApi.post(gateway + auth + '/pairing-code', { headers: localHeaders });
    expect(mint.status()).toBe(200);
    const { secret } = await mint.json();
    const label = `Pairing navigation test ${randomUUID()}`;
    try {
      const paired = await page.evaluate(async ({ auth, secret, label }) => {
        const response = await fetch(auth + '/pair', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ code: secret, label }),
        });
        return response.status;
      }, { auth, secret, label });
      expect(paired).toBe(200);
      const session = () => page.evaluate(async path => (await fetch(path)).json(), auth + '/session');
      const device = await session();
      expect(device.paired).toBe(true);
      const response = await page.goto(origin + '/~/', { waitUntil: 'commit' });
      expect(response?.fromServiceWorker()).toBe(true);
      expect(await session()).toMatchObject({ paired: true, device_id: device.device_id });
      const health = await page.evaluate(async path => (await fetch(path)).status, workspace + 'api/v1/health');
      expect(health).toBe(200);
      await page.goto(origin + '/worker-fixture');
      await page.evaluate(value => localStorage.setItem('lucidos-last-workspace', value), slug);
    } finally {
      const listed = await gatewayApi.get(gateway + auth + '/devices', { headers: localHeaders });
      expect(listed.status()).toBe(200);
      const devices: { id: string; label: string }[] = await listed.json();
      const testDevice = devices.find(device => device.label === label);
      if (testDevice) {
        const revoked = await gatewayApi.delete(gateway + auth + '/devices/' + testDevice.id, {
          headers: localHeaders,
        });
        expect(revoked.status()).toBe(204);
      }
    }

    for (const path of ['/~/', workspace, deepLink]) {
      const response = await page.goto(origin + path, { waitUntil: 'commit' });
      expect(response?.fromServiceWorker()).toBe(true);
      expect(response?.status()).toBe(path === '/~/' ? 200 : 401);
      expect(response?.headers()['content-type']).toContain('text/html');
      expect(response?.headers()['x-lucidos-pairing']).toBe('1');
      await expect(page.getByRole('heading', { name: 'Pair this device' })).toBeVisible();
      await expect(page).toHaveURL(origin + '/~/');
    }

    await page.evaluate(path => {
      const frame = document.createElement('iframe');
      frame.src = path;
      document.body.append(frame);
    }, deepLink);
    const frame = page.frameLocator(`iframe[src="${deepLink}"]`);
    await expect(frame.getByText('Reload the app to try again.')).toBeVisible();
    await expect(page.getByRole('heading', { name: 'Pair this device' })).toBeVisible();

    const refusal = await page.evaluate(async path => {
      const response = await fetch(path, { mode: 'same-origin', headers: { accept: 'text/html' } });
      return { status: response.status, error: (await response.json()).error };
    }, workspace);
    expect(refusal).toEqual({ status: 401, error: 'this device is not paired with Lucidos' });
    await Promise.all([
      page.waitForRequest(origin + '/~/?pair=01234567'),
      page.goto(origin + workspace + '?pair=01234567', { waitUntil: 'commit' }),
    ]);
  } finally {
    proxy.closeAllConnections();
    await new Promise<void>(resolve => proxy.close(() => resolve()));
  }
});
