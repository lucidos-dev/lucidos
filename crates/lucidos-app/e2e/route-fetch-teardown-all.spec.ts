import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { test, expect } from './fixtures';

let upstreamRequested = false;
const server = http.createServer((_req, res) => {
  upstreamRequested = true;
  res.writeHead(200, { 'content-type': 'text/plain' });
  res.write('start');
});

test.beforeAll(async () => {
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
});

test.afterAll(() => {
  server.closeAllConnections();
  server.close();
});

test('the page fixture unroutes a proxying handler still in flight at test end', async ({ page }) => {
  const upstream = `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
  await page.route('https://proxied.example.test/**', async (route) => {
    const response = await route.fetch({ url: upstream });
    await route.fulfill({ response });
  });

  await page.goto('about:blank');
  await page.evaluate(() => {
    void fetch('https://proxied.example.test/slow').catch(() => {});
  });
  await expect.poll(() => upstreamRequested).toBe(true);
});
