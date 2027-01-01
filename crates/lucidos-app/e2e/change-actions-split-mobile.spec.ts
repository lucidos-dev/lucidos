import { test, expect } from './fixtures';
import { navigateToApp, uniqueMessage, assertHealthy } from './helpers';
import { createCCThreadWithChange, cleanupCCThread } from './db-helpers';

test.describe('Change actions: the phone button', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
  });

  test('a tap opens the menu with Apply and Discard; Diff is standalone; Discard works', async ({ page }) => {
    const suffix = uniqueMessage('split').replace(/[^a-z0-9-]/g, '');
    const { threadId, changeId, branch, file } = createCCThreadWithChange(
      'E2E Split Button', suffix, { requiresRestart: true },
    );

    try {
      await page.addInitScript((tid: string) => {
        localStorage.setItem('lucidos-focused-thread', tid);
      }, threadId);
      await navigateToApp(page);

      const face = page.locator('.thread-action-buttons:visible .split-button-whole');
      await expect(face).toBeVisible({ timeout: 15_000 });
      await expect(face).toHaveAttribute('aria-label', /^Apply\*\./);
      await expect(page.locator('.thread-action-buttons:visible .split-button-caret')).toHaveCount(0);
      const box = (await face.boundingBox())!;
      expect(Math.abs(box.width - box.height)).toBeLessThan(1);

      await expect(page.locator('.thread-action-buttons:visible button[data-role="thread-diff"]')).toBeVisible();

      await face.click();
      const menu = page.locator('.split-button-menu:visible');
      await expect(menu).toBeVisible();
      await expect(menu.locator('button[role="menuitem"]')).toHaveText([/^Discard$/, /^Hold…$/, /^Apply\*$/]);
      await expect(menu.locator('button[data-role="thread-diff"]')).toHaveCount(0);
      const pending = await page.evaluate(async (cid) => {
        const body = await (await fetch('/api/v1/changes')).json();
        return (body.pending as Array<{ id: string }>).some(c => c.id === cid);
      }, changeId);
      expect(pending).toBe(true);

      await menu.locator('button:has-text("Discard")').first().click();
      const confirmBtn = page.locator('[data-role="confirm-ok"]:visible').first();
      if (await confirmBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await confirmBtn.click();
      }
      await page.waitForFunction(async (cid) => {
        const resp = await fetch('/api/v1/changes');
        const body = await resp.json();
        return !(body.pending as Array<{ id: string }>).find(c => c.id === cid);
      }, changeId, { timeout: 15_000 });
    } finally {
      cleanupCCThread(threadId, changeId, branch, file);
    }
  });

  test('a wide phone keeps the word on Apply, with the menu behind its caret', async ({ page }) => {
    const suffix = uniqueMessage('splitword').replace(/[^a-z0-9-]/g, '');
    const { threadId, changeId, branch, file } = createCCThreadWithChange(
      'E2E Split Word', suffix, { requiresRestart: true },
    );

    try {
      await page.setViewportSize({ width: 430, height: 844 });
      await page.addInitScript((tid: string) => {
        localStorage.setItem('lucidos-focused-thread', tid);
      }, threadId);
      await navigateToApp(page);

      const banner = page.locator('.thread-action-buttons:visible');
      await expect(banner).toHaveAttribute('data-composer-compact', 'picker', { timeout: 15_000 });
      await expect(banner.locator('.split-button-whole')).toHaveCount(0);
      const word = (await banner.locator('.action-slot-label').boundingBox())!;
      expect(word.width).toBeGreaterThan(20);

      await banner.locator('.split-button-caret').click();
      await expect(page.locator('.split-button-menu:visible button[role="menuitem"]'))
        .toHaveText([/^Discard$/, /^Hold…$/]);
    } finally {
      cleanupCCThread(threadId, changeId, branch, file);
    }
  });
});
