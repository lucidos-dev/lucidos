import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { randomUUID } from 'node:crypto';
import { rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { clearAllThreads, psql } from './db-helpers';
import { probeTouchAreas } from './touch-area-probe';
import { apiRequest, assertHealthy, navigateToApp, newThread, pickComposeDestination, sendMessage, waitForActionPanel } from './helpers';

const key = 'coding_agent_claude_path';
const reactionsKey = 'reactions_enabled';
const scope = `key IN ('${key}', '${reactionsKey}') AND device_id IS NULL`;
let previous: string;

test.afterEach(() => {
  psql(`BEGIN; DELETE FROM preferences WHERE ${scope};
    INSERT INTO preferences SELECT * FROM json_populate_recordset(NULL::preferences, '${previous.replaceAll("'", "''")}'::json); COMMIT;`);
});

test.beforeEach(async ({ page }) => {
  previous = psql(`SELECT COALESCE(json_agg(p), '[]'::json) FROM preferences p WHERE ${scope}`);
  const value = fileURLToPath(new URL('./fake-claude-code/claude.mjs', import.meta.url));
  expect((await apiRequest(page).put(`/api/v1/preferences?key=${key}`, { data: { value } })).ok()).toBe(true);
  expect((await apiRequest(page).put(`/api/v1/preferences?key=${reactionsKey}`, { data: { value: 'true' } })).ok()).toBe(true);
  clearAllThreads();
  await assertHealthy(page);
  await navigateToApp(page);
  await newThread(page);
  await pickComposeDestination(page);
});

function reactionPosted(page: Page) {
  return page.waitForResponse(res => res.request().method() === 'POST' && res.url().includes('/reactions') && res.ok());
}

test('reacting to a reply attaches without waking a new turn and survives reload', async ({ page }) => {
  await sendMessage(page, 'Say exactly: "Ready for reactions"');
  await waitForActionPanel(page, 'Archive', 120_000);
  const messages = page.locator('.reaction-row[data-side=message]');
  const replies = page.locator('.reaction-row[data-side=reply]');
  await expect(messages.getByLabel('Add reaction')).toBeVisible();
  const add = replies.first().getByLabel('Add reaction');
  await add.click();
  const picker = page.getByRole('dialog', { name: 'Add reaction' });
  const search = picker.getByLabel('Search emoji');
  await search.fill('qqqqqqqq');
  await expect(picker.getByText('No emoji matches')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(picker).toBeHidden();
  await add.click();
  await search.fill('tada');
  await expect(picker.getByText(':tada:')).toBeVisible();
  const added = reactionPosted(page);
  await page.keyboard.press('Enter');
  await added;
  await expect(picker).toBeHidden();
  const chip = replies.first().locator('.reaction-chip[data-emoji="🎉"]');
  await expect(chip).toHaveAttribute('aria-pressed', 'true');
  await expect(replies).toHaveCount(1);
  await expect(messages).toHaveCount(1);
  await page.reload();
  await chip.click({ button: 'right' });
  const details = page.getByRole('dialog', { name: 'Reactions' });
  await expect(details.getByText('You', { exact: true })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(details).toBeHidden();
  await expect(chip).toBeVisible();
  const removed = reactionPosted(page);
  await chip.click();
  await removed;
  await expect(chip).toHaveCount(0);
});

test('a CLI reaction alone completes without an empty reply', async ({ page }) => {
  await sendMessage(page, 'Probe reaction-only CLI');
  await waitForActionPanel(page, 'Archive', 120_000);
  await page.locator('.reaction-row[data-side=message]').locator('.reaction-chip[data-emoji="👍"]').click({ button: 'right' });
  await expect(page.getByRole('dialog', { name: 'Reactions' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Remove', exact: true })).toHaveCount(0);
  await expect(page.locator('.reaction-row[data-side=reply]')).toHaveCount(0);
  await expect(page.getByText(/finished without writing a reply/i)).toHaveCount(0);
});

test('each message keeps its own emojis and copy button', async ({ page }) => {
  const until = join(tmpdir(), `lucidos-e2e-messages-${randomUUID()}`);
  const long = `${'Words that fill the line and wrap on every screen. '.repeat(8)}End.`;
  const code = 'Run this:\n\n```\nnpm test\n```';
  try {
    await sendMessage(page, `Probe messages: ${JSON.stringify({ messages: ['Short.', long, code, 'Last one.'], until })}`);
    const messages = page.locator('.response-message');
    await expect(messages).toHaveCount(3, { timeout: 60_000 });

    const boxes = () => messages.evaluateAll(all => all.map((message) => {
      const row = message.querySelector('.reaction-row')!.getBoundingClientRect();
      const words = document.createTreeWalker(message.querySelector('.response-chunk')!, NodeFilter.SHOW_TEXT);
      const lines: DOMRect[] = [];
      while (words.nextNode()) {
        const range = document.createRange();
        range.selectNodeContents(words.currentNode);
        lines.push(...range.getClientRects());
      }
      const covered = lines.some(text => text.width > 0
        && text.right > row.left + 1 && text.left < row.right - 1
        && text.bottom > row.top + 1 && text.top < row.bottom - 1);
      const clear = row.top - message.querySelector('.response-chunk')!.getBoundingClientRect().bottom;
      return { covered, clear, inside: row.right <= innerWidth };
    }));
    await expect.poll(async () => (await boxes()).map(({ covered, inside }) => ({ covered, inside })))
      .toEqual(Array(3).fill({ covered: false, inside: true }));
    for (const { clear } of await boxes()) expect(clear).toBeGreaterThanOrEqual(8);

    await messages.first().hover();
    await messages.first().getByLabel('Add reaction').click();
    const picker = page.getByRole('dialog', { name: 'Add reaction' });
    await picker.getByLabel('Search emoji').fill('tada');
    await expect(picker.getByText(':tada:')).toBeVisible();
    const added = reactionPosted(page);
    await page.keyboard.press('Enter');
    await added;

    writeFileSync(until, '');
    await expect(messages).toHaveCount(4, { timeout: 60_000 });
    await waitForActionPanel(page, 'Archive', 120_000);
    const chip = '.reaction-chip[data-emoji="🎉"]';
    await expect(messages.first().locator(chip)).toBeVisible();
    await expect(page.locator(chip)).toHaveCount(1);
    await expect.poll(async () => (await boxes()).some(({ covered }) => covered)).toBe(false);

    await page.reload();
    await expect(messages.first().locator(chip)).toBeVisible();
    await expect(page.locator(chip)).toHaveCount(1);
    if (await page.evaluate(() => matchMedia('(max-width: 768px)').matches)) {
      await page.addStyleTag({ content: '.scroll-to-top, .scroll-to-bottom, .follow-toggle { display: none !important; }' });
      const { measured, faults } = await probeTouchAreas(page, '.response-message-controls');
      expect(measured).toBeGreaterThan(0);
      expect(faults).toEqual([]);
    }
    await expect(messages).toHaveCount(4);

    await page.evaluate(() => {
      navigator.clipboard.writeText = async (text) => { document.body.dataset.copied = text; };
    });
    await messages.nth(2).hover();
    await messages.nth(2).getByLabel('Copy message').click();
    await expect(page.getByText('Message copied')).toBeVisible();
    expect(await page.evaluate(() => document.body.dataset.copied)).toBe(code);
  } finally {
    writeFileSync(until, '');
    rmSync(until);
  }
});
