import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { appPath, createIframeAppFixture } from './db-helpers';
import { apiRequest, navigateToApp, waitForEventStream } from './helpers';


const APP_A = 'e2e-storage-a';
const APP_B = 'e2e-storage-b';

const appHtml = (id: string) => `<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><script src="/api/v1/sdk.js"></script></head>
<body>
<div id="seen"></div>
<div id="count"></div>
<div id="origin"></div>
<div id="landing"></div>
<script>
  document.getElementById('origin').textContent = self.origin;
  document.getElementById('landing').textContent = location.hash + ' ' + (lucidos.params().label || '');
  lucidos.storage.ready.then(function () {
    var seen = lucidos.storage.local.getItem('who');
    document.getElementById('count').textContent = String(lucidos.storage.local.length);
    if (seen === null) lucidos.storage.local.setItem('who', '${id}');
    document.getElementById('seen').textContent = seen === null ? 'nothing' : seen;
  });
</script>
</body>
</html>
`;

let fixtures: Array<{ cleanup: () => void }> = [];

const frameOf = (page: Page, id: string) =>
  page.frameLocator(`iframe[data-role="app-ui-frame"][src*="/app/${id}/"]:visible`);

async function openApp(page: Page, id: string): Promise<void> {
  const res = await apiRequest(page).post('/api/v1/ui/navigate', {
    headers: { 'content-type': 'application/json' },
    data: { target: 'app', params: { app_id: id } },
  });
  expect(res.ok(), `POST /api/v1/ui/navigate app ${id} -> ${res.status()}`).toBeTruthy();
}

async function claimStored(page: Page, id: string): Promise<void> {
  await expect.poll(() => page.evaluate((app) => {
    for (let i = 0; i < localStorage.length; i++) {
      if (localStorage.key(i)?.endsWith(`appbridge:${app}:app:who`)) return true;
    }
    return false;
  }, id)).toBe(true);
}

test.describe('app storage in an isolated app frame', () => {
  test.beforeAll(() => {
    fixtures = [APP_A, APP_B].map((id) => createIframeAppFixture(id, {
      manifest: { id, name: `Storage ${id}`, description: 'e2e fixture' },
      html: appHtml(id),
      js: '',
      extra: { 'document.html': '<!doctype html><title>App document</title>' },
    }));
  });

  test.afterAll(() => {
    for (const f of fixtures) f.cleanup();
  });

  test('a raw active app file has an opaque origin outside the frame', async ({ page }) => {
    const response = await page.goto(`${appPath(APP_A)}document.html`);
    expect(response?.ok()).toBe(true);
    await expect(page).toHaveTitle('App document');
    expect(await page.evaluate(() => self.origin)).toBe('null');
  });

  test('a popout loads the app through the shell and keeps bridge storage', async ({ page }) => {
    await navigateToApp(page);
    await waitForEventStream(page);
    await openApp(page, APP_A);
    await claimStored(page, APP_A);

    const popout = page.locator('a.app-open-in-tab:visible');
    const more = page.locator('.content-header-more:visible');
    await expect(popout.or(more).first()).toBeVisible();
    if (!(await popout.isVisible())) await more.click();
    await expect(popout).toHaveAttribute('href', new RegExp(`/#app=${APP_A}$`));
    const [tab] = await Promise.all([page.waitForEvent('popup'), popout.click()]);
    await expect(frameOf(tab, APP_A).locator('#origin')).toHaveText('null');
    await expect(frameOf(tab, APP_A).locator('#seen')).toHaveText(APP_A);
  });

  test('a value survives a reload, and no app sees another\'s keys', async ({ page }) => {
    await navigateToApp(page);
    await waitForEventStream(page);

    await openApp(page, APP_A);
    await expect(frameOf(page, APP_A).locator('#seen')).toHaveText('nothing', { timeout: 15_000 });
    const response = await page.request.get(appPath(APP_A));
    const sandbox = response.headers()['content-security-policy'];
    expect(sandbox).toMatch(/^sandbox\b/);
    expect(sandbox).not.toContain('allow-same-origin');
    expect(sandbox).toContain('allow-popups-to-escape-sandbox');
    await claimStored(page, APP_A);

    await page.reload();
    await expect(frameOf(page, APP_A).locator('#seen')).toHaveText(APP_A, { timeout: 15_000 });

    await waitForEventStream(page);
    await openApp(page, APP_B);
    await expect(frameOf(page, APP_B).locator('#seen')).toHaveText('nothing', { timeout: 15_000 });
    await expect(frameOf(page, APP_B).locator('#count')).toHaveText('0');
    await claimStored(page, APP_B);

    await openApp(page, APP_A);
    await expect(frameOf(page, APP_A).locator('#seen')).toHaveText(APP_A, { timeout: 15_000 });
    await expect(frameOf(page, APP_A).locator('#count')).toHaveText('1');
  });
});
