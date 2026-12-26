import { test, expect, Page } from './fixtures';
import {
  COMPOSER_FOLD_TRIGGER,
  assertHealthy,
  closeComposerFold,
  composerControl,
  followToggle,
  navigateToApp,
  setVoiceEnabled,
  uniqueMessage,
  waitForVisibleInput,
} from './helpers';
import { cleanupCCThread, createCCThreadWithChange, ensureHomeThread } from './db-helpers';


const WIDTH_LADDER = [390, 340, 300, 270, 240, 220, 200, 180];

test.describe('the composer row folds its middle when it runs out of room', () => {
  test.beforeAll(async ({ browser }) => {
    const page = await browser.newPage();
    await setVoiceEnabled(page, true);
    await page.close();
  });

  test.afterAll(async ({ browser }) => {
    const page = await browser.newPage();
    await setVoiceEnabled(page, false);
    await page.close();
  });

  test('folds the leading toggles before attach image', async ({ page }) => {
    const restore = page.viewportSize();
    const home = ensureHomeThread();
    await navigateToApp(page);
    await page.evaluate((tid) => { location.hash = `#thread=${tid}`; }, home);
    const input = await waitForVisibleInput(page);
    await input.fill('a draft beside the folded row');

    const more = page.locator(COMPOSER_FOLD_TRIGGER);
    const attach = page.locator('.prompt-actions-row [data-role="attach-image"]:visible');
    const follow = followToggle(page);
    let foldedAt = 0;
    for (const width of WIDTH_LADDER) {
      await page.setViewportSize({ width, height: restore?.height ?? 812 });
      const folded = await expect.poll(async () => (await more.count()) > 0 && (await attach.count()) === 0, { timeout: 1_000 })
        .toBe(true).then(() => true, () => false);
      if (folded) { foldedAt = width; break; }
    }
    expect(foldedAt, `the row never folded, down to ${WIDTH_LADDER.at(-1)}px`).toBeGreaterThan(0);

    await expect(attach).toHaveCount(0);
    await expect(page.locator('.prompt-actions-row .control-menu:visible')).toHaveCount(0);
    await expect(await composerControl(page, '[data-role="call-toggle"]')).toHaveAttribute('role', 'menuitemcheckbox');
    await expect(page.locator('.thread-overflow-menu [data-role="follow-live-edge"]')).toHaveCount(0);
    await closeComposerFold(page);
    await expect(follow).toBeVisible();
    await expect(page.locator('.prompt-actions-row [data-role="follow-live-edge"]')).toHaveCount(0);
    await expect(page.locator('.send-cancel-morph:visible')).toHaveCount(1);

    const folded = await composerControl(page, '[data-role="attach-image"]');
    await expect(folded).toHaveAttribute('role', 'menuitem');
    await page.keyboard.press('Escape');

    await input.fill('');
    await expect.poll(() => input.inputValue()).toBe('');

    const startWidth = Math.max(restore?.width ?? 390, foldedAt);
    await page.setViewportSize({ width: startWidth, height: restore?.height ?? 812 });
    if (foldedAt < startWidth) await expect.poll(() => attach.count()).toBe(1);
    await expect(follow).toBeVisible();
    await expect(page.locator('.prompt-actions-row .rung-pill:visible')).toHaveCount(1);

    await assertHealthy(page);
  });
});

test.describe('the icons shrink to their floor before one folds', () => {
  test.use({ viewport: { width: 320, height: 852 } });

  const readRow = (page: Page) => page.evaluate(() => {
    const row = Array.from(document.querySelectorAll<HTMLElement>('.prompt-actions-row'))
      .find((r) => r.getBoundingClientRect().width > 0)!;
    const cs = getComputedStyle(row);
    const right = row.querySelector<HTMLElement>('.prompt-actions-right')!;
    const items = Array.from(row.querySelectorAll<HTMLElement>('[data-row-item]'));
    const least = items.reduce((sum, item) => {
      const style = getComputedStyle(item);
      const width = item.getBoundingClientRect().width;
      return sum + (Number(style.flexShrink) > 0 ? Math.min(width, parseFloat(style.minWidth)) : width);
    }, 0);
    const gaps = (items.filter((item) => right.contains(item)).length - 1) * parseFloat(getComputedStyle(right).columnGap);
    return {
      room: row.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight),
      need: least + gaps,
      icons: items.filter((item) => item.matches('.icon-btn') || item.querySelector('.icon-btn')).length,
      folded: !!row.querySelector('[data-fold-key=""]'),
    };
  });

  const settledRow = async (page: Page, folded: boolean, when: string) => {
    await expect.poll(async () => (await readRow(page)).folded, { message: when, timeout: 10_000 }).toBe(folded);
    return readRow(page);
  };

  const setScale = (page: Page, scale: number) => page.evaluate(
    (s) => document.documentElement.style.setProperty('--user-ui-scale', `${s}%`), scale,
  );

  test('folds one pixel below the room its floors need, and unfolds after a scale round trip', async ({ page }) => {
    const suffix = uniqueMessage('floor').replace(/[^a-z0-9-]/g, '');
    const { threadId, changeId, branch, file } = createCCThreadWithChange('E2E Icon Floor', suffix);
    try {
      await setVoiceEnabled(page, false);
      await page.addInitScript((tid: string) => localStorage.setItem('lucidos-focused-thread', tid), threadId);
      await navigateToApp(page);
      await (await waitForVisibleInput(page)).fill('a draft');
      await expect(page.locator('.rung-control:visible[data-pending]')).toHaveCount(0);

      const standing = await settledRow(page, false, 'the usual icons folded at 320 px');
      expect(standing.icons, 'the row lost an icon').toBeGreaterThanOrEqual(4);

      const spare = Math.floor(standing.room - standing.need);
      expect(spare, 'the row has no room to spare at 320 px').toBeGreaterThanOrEqual(0);
      await page.setViewportSize({ width: 320 - spare, height: 852 });
      await settledRow(page, false, 'an icon folded while every floor still fit');
      await page.setViewportSize({ width: 320 - spare - 2, height: 852 });
      await settledRow(page, true, 'the row overflowed instead of folding');

      await page.setViewportSize({ width: 320, height: 852 });
      await settledRow(page, false, 'the row stayed folded once it had the room');
      await setScale(page, 125);
      await settledRow(page, true, 'nothing folded at 125 %');
      await setScale(page, 100);
      const back = await settledRow(page, false, 'the icons stayed folded after the scale came back');
      expect(back.icons).toBe(standing.icons);
    } finally {
      cleanupCCThread(threadId, changeId, branch, file);
    }
  });
});
