import { test, expect } from './fixtures';
import { appPath, createIframeAppFixture } from './db-helpers';
import { gotoWithRetry } from './helpers';

const APP_ID = 'e2e-back-navigation-test';
const LOAD_HOLD = '/e2e-hold-load.png';
let fixture: { cleanup: () => void };

test.use({ serviceWorkers: 'block' });

test.beforeAll(() => {
  fixture = createIframeAppFixture(APP_ID, {
    manifest: { id: APP_ID, name: 'Back navigation test', description: 'e2e fixture' },
    html: '<!DOCTYPE html><html><head><title>Back</title></head><body><div id="ready">ready</div></body></html>',
    js: '',
  });
});

test.afterAll(() => {
  fixture.cleanup();
});

test('going back to the page loads the open app as the shell, not as the app', async ({ page }) => {
  await page.route(`**${LOAD_HOLD}`, async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 3000));
    await route.fulfill({ status: 204 });
  });
  await page.addInitScript(({ id, hold }) => {
    if (window.top !== window.self) return;
    localStorage.setItem('app-window-open', id);
    document.addEventListener('DOMContentLoaded', () => { new Image().src = hold; });
  }, { id: APP_ID, hold: LOAD_HOLD });

  const sites: Array<Promise<string | null>> = [];
  page.on('request', (request) => {
    if (!request.isNavigationRequest() || !request.url().includes(appPath(APP_ID))) return;
    sites.push(request.headerValue('sec-fetch-site'));
  });
  const ready = page.frameLocator('iframe[data-role="app-ui-frame"]:visible').locator('#ready');

  await gotoWithRetry(page, '/');
  await expect(ready).toBeVisible({ timeout: 10_000 });
  await page.goto('/api/v1/health');
  const before = sites.length;
  await page.goBack();
  await expect(ready).toBeVisible({ timeout: 10_000 });

  expect(sites.length).toBeGreaterThan(before);
  expect(await Promise.all(sites)).not.toContain('cross-site');
});
