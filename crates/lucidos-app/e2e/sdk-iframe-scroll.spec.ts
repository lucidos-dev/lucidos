import { test, expect, type Page } from './fixtures';
import { appPath, createIframeAppFixture } from './db-helpers';
import type { Frame } from '@playwright/test';
import { gotoStandaloneApp } from './helpers';


const APP_ID = 'e2e-sdk-scroll-test';
let fixture: { cleanup: () => void };

test.describe('SDK iframe scroll memory', () => {
  test.beforeAll(() => {
    fixture = createIframeAppFixture(APP_ID, {
      manifest: { id: APP_ID, name: 'SDK scroll test', description: 'e2e fixture' },
      html: `<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8">
<title>Scroll test</title>
<script src="/api/v1/sdk.js"></script>
<style>body { margin: 0; padding: 0; } .row { height: 50px; border-bottom: 1px solid #ccc; }</style>
</head>
<body>
<script src="script.js"></script>
</body>
</html>
`,
      js: `
// Render 200 rows = ~10000px tall. Tall enough to scroll meaningfully.
for (let i = 0; i < 200; i++) {
  const div = document.createElement('div');
  div.className = 'row';
  div.textContent = 'Row ' + i;
  document.body.appendChild(div);
}
`,
    });
  });

  test.afterAll(() => {
    fixture.cleanup();
  });

  async function openAndScroll(page: Page, appId: string, y: number): Promise<Frame> {
    const app = await gotoStandaloneApp(page, appPath(appId));
    await expect(app.locator('.row').nth(199)).toBeAttached({ timeout: 5000 });
    await app.evaluate((top) => { document.documentElement.scrollTop = top; }, y);
    expect(await app.evaluate(() => window.scrollY)).toBeGreaterThan(500);
    return app;
  }

  async function leavePage(app: Frame): Promise<void> {
    await app.evaluate(() => window.dispatchEvent(new Event('pagehide')));
  }

  async function savedScroll(page: Page, appId: string): Promise<string | null> {
    return page.evaluate((id) => {
      for (let i = 0; i < sessionStorage.length; i++) {
        const key = sessionStorage.key(i)!;
        if (key.endsWith(`lucidos-scroll-app-${id}`)) return sessionStorage.getItem(key);
      }
      return null;
    }, appId);
  }

  test('restores scrollY when the host already holds a value for this app', async ({ page }) => {
    const app = await openAndScroll(page, APP_ID, 1000);
    await leavePage(app);
    await expect.poll(() => savedScroll(page, APP_ID)).not.toBeNull();

    const reopened = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect.poll(() => reopened.evaluate(() => window.scrollY), { timeout: 3000 }).toBeGreaterThan(500);
  });

  test('saves scrollY on pagehide so the next mount restores it', async ({ page }) => {
    const app = await openAndScroll(page, APP_ID, 1000);
    await leavePage(app);

    await expect.poll(async () => Number(await savedScroll(page, APP_ID))).toBeGreaterThan(500);
  });

  test('does not bleed scroll across different apps', async ({ page }) => {
    const otherId = APP_ID + '-other';
    const other = createIframeAppFixture(otherId, {
      manifest: { id: otherId, name: 'Other app', description: 'e2e fixture' },
      html: `<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><script src="/api/v1/sdk.js"></script>
<style>body { margin: 0; padding: 0; } .row { height: 50px; }</style></head>
<body><script src="script.js"></script></body>
</html>`,
      js: `
for (let i = 0; i < 200; i++) {
  const d = document.createElement('div');
  d.className = 'row';
  d.textContent = 'B ' + i;
  document.body.appendChild(d);
}
`,
    });

    try {
      const app = await openAndScroll(page, APP_ID, 1000);
      await leavePage(app);
      await expect.poll(async () => Number(await savedScroll(page, APP_ID))).toBeGreaterThan(500);

      const otherApp = await gotoStandaloneApp(page, appPath(otherId));
      await expect(otherApp.locator('.row').nth(199)).toBeAttached({ timeout: 5000 });
      await page.waitForTimeout(500);

      expect(await otherApp.evaluate(() => window.scrollY)).toBe(0);
    } finally {
      other.cleanup();
    }
  });
});
