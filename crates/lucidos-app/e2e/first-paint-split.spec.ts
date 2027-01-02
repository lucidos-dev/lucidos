import { deferredGroupNames } from '../vite/smallLazyChunks';
import { test, expect } from './fixtures';
import { navigateToApp, waitForVisibleInput } from './helpers';

test.describe('first-paint split', () => {
  test('startup reaches the engine before the shell draws anything', async ({ page }) => {
    await page.addInitScript(() => {
      const w = window as unknown as { __healthFetchAt?: number; __shellAt?: number };
      const realFetch = window.fetch.bind(window);
      window.fetch = (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (w.__healthFetchAt === undefined && /\/api\/v1\/health$/.test(url)) {
          w.__healthFetchAt = performance.now();
        }
        return realFetch(input, init);
      };
      new MutationObserver((_, observer) => {
        if (document.querySelector('.app-shell')) {
          w.__shellAt = performance.now();
          observer.disconnect();
        }
      }).observe(document, { childList: true, subtree: true });
    });

    await navigateToApp(page);

    const times = await page.evaluate(() => {
      const w = window as unknown as { __healthFetchAt?: number; __shellAt?: number };
      return { fetchAt: w.__healthFetchAt, shellAt: w.__shellAt };
    });
    expect(times.fetchAt, 'startup must probe the engine').toBeDefined();
    expect(times.shellAt, 'the shell must render').toBeDefined();
    expect(times.fetchAt!).toBeLessThan(times.shellAt!);
  });

  test('the shell chunk is preloaded, and the idle chunk loads after the splash', async ({ page }) => {
    const scripts: string[] = [];
    page.on('request', (r) => {
      if (r.resourceType() === 'script') scripts.push(new URL(r.url()).pathname);
    });

    await page.addInitScript(() => performance.setResourceTimingBufferSize(2000));
    await navigateToApp(page);
    await expect(page.locator('.boot-splash')).toHaveCount(0);

    const html = await page.evaluate(() => document.head.innerHTML);
    expect(html, 'index.html must modulepreload the shell chunk').toMatch(/rel="modulepreload"[^>]*shell-[\w-]+\.js/);

    await expect.poll(() => scripts.some((p) => /\/BrandMenuRows-[\w-]+\.js$/.test(p))).toBe(true);

    await expect.poll(() => page.evaluate(groups => {
      const lifted = performance.getEntriesByName('lucidos:boot:splashLifted')[0]?.startTime;
      if (lifted === undefined) return ['missing splash milestone'];
      const resources = performance.getEntriesByType('resource');
      return groups.filter(group => {
        const script = resources.find(r => r.name.includes(`/${group}-`) && r.name.endsWith('.js'));
        return !script || script.startTime < lifted;
      });
    }, deferredGroupNames), { message: 'Each optional script should load after the splash lifts' }).toEqual([]);
  });

  test('the brand menu never draws without its workspace row', async ({ page }) => {
    await page.addInitScript(() => {
      const w = window as unknown as { __menuWithoutRow?: boolean };
      new MutationObserver(() => {
        const menu = document.querySelector('.brand-menu');
        if (menu && !menu.textContent?.includes('Workspaces')) w.__menuWithoutRow = true;
      }).observe(document, { childList: true, subtree: true });
    });

    await navigateToApp(page);
    await page.locator('[data-role="brand-menu-toggle"]:visible').first().click();
    await expect(page.locator('.brand-menu')).toBeVisible();
    await expect(page.locator('.brand-menu')).toContainText('Workspaces');

    const sawEmpty = await page.evaluate(
      () => (window as unknown as { __menuWithoutRow?: boolean }).__menuWithoutRow ?? false,
    );
    expect(sawEmpty).toBe(false);
  });
});

test.describe('cold chunk loading', () => {
  test.use({ serviceWorkers: 'block' });

  test('cold search owns typing while its chunk loads', async ({ page }) => {
    let release!: () => void;
    const held = new Promise<void>(resolve => { release = resolve; });
    let intercepted = false;
    await page.route(/\/workspace-search-[\w-]+\.js$/, async route => {
      intercepted = true;
      await held;
      await route.continue();
    });
    try {
      await navigateToApp(page);
      const composer = await waitForVisibleInput(page);
      await composer.fill('draft');
      await page.keyboard.press('ControlOrMeta+k');
      await page.keyboard.type('needle');
      await expect(composer).toHaveValue('draft');
      await expect(page.locator('.search-everywhere-input')).toHaveValue('needle');
      await expect.poll(() => intercepted).toBe(true);
      await expect(page.locator('.search-everywhere-tab')).toHaveCount(0);
    } finally {
      release();
    }
    await expect(page.locator('.search-everywhere-tab').first()).toBeVisible();
    await expect(page.locator('.search-everywhere-input')).toHaveValue('needle');
  });
});
