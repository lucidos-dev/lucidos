import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { ensureMobileView, gotoWithRetry, patchBootstrap, waitForPaneAtRest } from './helpers';

test.use({ serviceWorkers: 'block' });

const SOURCE = 'https://example.com/habit-tracker';

async function openPluginRow(page: Page, description: string, scale: number) {
  const catalog = {
    marketplaces: [{ id: 'mkt-e2e', name: 'E2E Marketplace', source: SOURCE }],
    plugins: [{
      marketplace_id: 'mkt-e2e', marketplace_name: 'E2E Marketplace', id: 'habit-tracker', name: 'Habit Tracker',
      description,
      version: '0.1.0', source: SOURCE, manifest: {}, content: ['apps'], categories: [], files_count: 3,
      status: 'available', engine_requirement: '>=0.1.0', engine_compatible: true,
      media: { screenshots: [], videos: [], problems: [] },
    }],
    errors: [], scanned_at: null, scanning: false, scan_error: null,
  };
  await page.route('**/api/v1/plugins/catalog', route => route.fulfill({ json: catalog }));
  await patchBootstrap(page, () => ({ plugin_catalog: { data: catalog } }));
  await page.addInitScript(() => {
    localStorage.setItem('lucidos-active-menu-item', 'plugins');
    localStorage.setItem('lucidos-plugins-installed-only', 'false');
  });
  await gotoWithRetry(page, '/');
  const row = page.locator('.app-store-plugin-row[data-plugin-id="habit-tracker"]').first();
  const button = row.locator('.list-row-actions .action-btn');
  await expect(button).toBeAttached();
  await page.evaluate(percent => document.documentElement.style.setProperty('--user-ui-scale', `${percent}%`), scale);
  await ensureMobileView(page, 'content');
  await waitForPaneAtRest(page);
  await row.evaluate(el => el.scrollIntoView({ block: 'center' }));
  await expect(button).toBeInViewport();
  return row;
}

const LONG = 'Track one habit a day, see every streak on one page, get a reminder before the day ends, and share a monthly report with the people who keep you going through the whole year.';

for (const scale of [75, 100, 150]) {
  test(`a plugin row description keeps two lines clear of its button at ${scale}% scale`, async ({ page }) => {
    const row = await openPluginRow(page, LONG, scale);
    const box = await row.evaluate((el) => {
      const rect = (selector: string) => el.querySelector(selector)!.getBoundingClientRect();
      const text = document.createRange();
      text.selectNodeContents([...el.querySelector('.app-store-plugin-description p')!.childNodes].find(node => node.nodeType === Node.TEXT_NODE)!);
      const description = rect('.app-store-plugin-description');
      const button = rect('.list-row-actions .action-btn');
      const space = rect('.app-store-plugin-action-space');
      const lines = [...text.getClientRects()].filter(line => line.top < description.bottom - 1);
      const lineHeight = parseFloat(getComputedStyle(el.querySelector('.app-store-plugin-description')!).lineHeight);
      return {
        tops: [rect('.app-store-plugin-icon').top, rect('.list-row-name').top, button.top],
        spaceOffset: Math.max(...(['top', 'bottom', 'left', 'right'] as const).map(side => Math.abs(space[side] - button[side]))),
        shownLines: Math.round(description.height / lineHeight),
        overlapping: lines.filter(line => line.right > button.left && line.top < button.bottom && line.bottom > button.top).length,
        firstLineBesideButton: lines[0].top < button.bottom,
      };
    });
    expect(Math.max(...box.tops) - Math.min(...box.tops), 'icon, title and button share a top edge').toBeLessThanOrEqual(1);
    expect(box.spaceOffset, 'the text keeps clear of exactly the button').toBeLessThanOrEqual(1);
    expect(box).toMatchObject({ shownLines: 2, overlapping: 0, firstLineBesideButton: true });
  });

  for (const description of [LONG, 'Track habits.']) {
    test(`the row button keeps its whole tap area at ${scale}% scale beside ${description.length} characters`, async ({ page }) => {
      const row = await openPluginRow(page, description, scale);
      const reach = await row.evaluate((el) => {
        const button = el.querySelector('.list-row-actions .action-btn')!;
        const face = button.getBoundingClientRect();
        const middle = face.left + face.width / 2;
        const half = Math.max(44, face.height) / 2;
        const top = face.top + face.height / 2 - half;
        const bottom = top + 2 * half;
        const hits = (y: number) => button.contains(document.elementFromPoint(middle, y));
        const text = document.createRange();
        text.selectNodeContents([...el.querySelector('.app-store-plugin-description p')!.childNodes].find(node => node.nodeType === Node.TEXT_NODE)!);
        const covered = [...text.getClientRects()]
          .filter(line => line.right > face.left && line.top < bottom - 1 && line.bottom > top + 1).length;
        return { top: hits(top + 1), bottom: hits(bottom - 1), covered };
      });
      expect(reach).toEqual({ top: true, bottom: true, covered: 0 });
    });
  }
}

test('the second description line runs below the button', async ({ page }) => {
  const row = await openPluginRow(page, LONG, 100);
  const overrun = await row.evaluate((el) => {
    const text = document.createRange();
    text.selectNodeContents([...el.querySelector('.app-store-plugin-description p')!.childNodes].find(node => node.nodeType === Node.TEXT_NODE)!);
    return text.getClientRects()[1].right - el.querySelector('.list-row-actions .action-btn')!.getBoundingClientRect().left;
  });
  expect(overrun).toBeGreaterThan(0);
});
