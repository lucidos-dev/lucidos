import { test, expect, type Page } from './fixtures';
import {
  assertHealthy, navigateToApp, ensureOnThreadPane, newThread, waitForVisibleInput, hideDashboardRail,
} from './helpers';


const ROW = '.prompt-actions-row:visible';

async function capRow(page: Page, rem: number): Promise<void> {
  await page.evaluate((contentRem) => {
    const row = Array.from(document.querySelectorAll<HTMLElement>('.prompt-actions-row'))
      .find((r) => r.getBoundingClientRect().width > 0)!;
    const cs = getComputedStyle(row);
    const remPx = parseFloat(getComputedStyle(document.documentElement).fontSize);
    const padding = parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight);
    row.style.maxWidth = `${contentRem * remPx + padding}px`;
  }, rem);
}

async function uncapRow(page: Page): Promise<void> {
  await page.evaluate(() => {
    document.querySelectorAll<HTMLElement>('.prompt-actions-row').forEach((r) => { r.style.maxWidth = ''; });
  });
}

test.describe('The composer row picks its faces by its own width', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
    await page.setViewportSize({ width: 2200, height: 1000 });
    await hideDashboardRail(page);
    await navigateToApp(page);
    await newThread(page);
    await ensureOnThreadPane(page);
    await waitForVisibleInput(page);
    await expect(page.locator(`${ROW} .rung-pill:not([data-pending])`)).toBeVisible();
  });

  test('a narrowing row shrinks the picker, then the action button, before any icon folds', async ({ page }) => {
    const row = page.locator(ROW);
    const pill = row.locator('.rung-pill');
    const send = row.locator('.send-cancel-morph');
    await expect(row).not.toHaveAttribute('data-composer-compact', /.*/);
    const wide = { pill: (await pill.boundingBox())!.width, send: (await send.boundingBox())!.width };
    await expect(row.locator('.rung-step').first()).toBeVisible();

    for (const rem of [30, 22]) {
      await capRow(page, rem);
      await expect(row).toHaveAttribute('data-composer-compact', 'picker');
      await expect(row.locator('.rung-step').first()).toBeHidden();
      await expect.poll(async () => (await pill.boundingBox())!.width).toBeLessThan(wide.pill);
      expect((await send.boundingBox())!.width).toBeCloseTo(wide.send, 0);
      await expect(send.locator('.action-slot-label')).toBeInViewport();
      await expect(row.locator('[data-fold-key=""]')).toHaveCount(0);
    }

    await capRow(page, 21);
    await expect(row).toHaveAttribute('data-composer-compact', 'all');
    await expect.poll(async () => (await send.boundingBox())!.width).toBeLessThan(wide.send / 2);
    await expect(row.locator('[data-fold-key=""]')).toHaveCount(0);
    expect((await pill.boundingBox())!.height).toBeCloseTo(28, 0);

    await uncapRow(page);
    await expect(row).not.toHaveAttribute('data-composer-compact', /.*/);
    await expect.poll(async () => (await send.boundingBox())!.width).toBeCloseTo(wide.send, 0);
    await expect.poll(async () => (await pill.boundingBox())!.width).toBeCloseTo(wide.pill, 0);
  });
});
