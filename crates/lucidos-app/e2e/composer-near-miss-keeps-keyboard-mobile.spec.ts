import { randomUUID } from 'crypto';
import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { assertHealthy, ensureOnThreadPane, isMobileViewport, navigateToApp, openThreadDrawer, touchPress, waitForPaneAtRest } from './helpers';
import { psql } from './db-helpers';

const KEYBOARD_APP_HEIGHT_PX = 478;

interface Rect { left: number; right: number; top: number; bottom: number }

interface NearMiss { name: string; at: (send: Rect) => { x: number; y: number } }

const centreX = (r: Rect) => Math.round((r.left + r.right) / 2);
const centreY = (r: Rect) => Math.round((r.top + r.bottom) / 2);

const NEAR_MISSES_RECORDED_ON_AN_IPHONE: NearMiss[] = [
  { name: '16 px below Send, under the composer box', at: (r) => ({ x: centreX(r), y: Math.round(r.bottom) + 16 }) },
  { name: '15 px right of Send, beside the composer box', at: (r) => ({ x: Math.round(r.right) + 15, y: centreY(r) }) },
];

async function sendRect(page: Page): Promise<Rect> {
  const send = page.locator('button[aria-label="Send message"]:visible:not(:disabled)').first();
  await expect(send).toBeVisible({ timeout: 10_000 });
  const box = await send.boundingBox();
  expect(box, 'the Send button never rendered').not.toBeNull();
  return { left: box!.x, right: box!.x + box!.width, top: box!.y, bottom: box!.y + box!.height };
}

async function armBlurWatch(page: Page): Promise<void> {
  await page.evaluate(() => {
    const w = window as unknown as { __promptBlurs: number };
    w.__promptBlurs = 0;
    for (const el of document.querySelectorAll('[data-role="prompt-input"]')) {
      el.addEventListener('focusout', () => { w.__promptBlurs += 1; });
    }
  });
}

const promptBlurs = (page: Page) => page.evaluate(() => (window as unknown as { __promptBlurs: number }).__promptBlurs);

async function raiseKeyboard(page: Page): Promise<void> {
  await page.evaluate((h: number) => {
    const viewport = window.visualViewport!;
    Object.defineProperty(viewport, 'height', { configurable: true, value: h });
    viewport.dispatchEvent(new Event('resize'));
  }, KEYBOARD_APP_HEIGHT_PX);
  await expect(page.locator('html')).toHaveAttribute('data-keyboard-shrunk', '');
  await expect.poll(() => page.evaluate(() => document.documentElement.style.getPropertyValue('--app-height')))
    .toBe(`${KEYBOARD_APP_HEIGHT_PX}px`);
}

async function expectNearMissesKeepTheKeyboard(page: Page, draft: string): Promise<void> {
  const input = page.locator('[data-role="prompt-input"]:visible').first();
  await input.focus();
  await input.fill(draft);
  await expect(page.locator('html')).toHaveAttribute('data-keyboard-active', '');
  await raiseKeyboard(page);
  await armBlurWatch(page);

  for (const miss of NEAR_MISSES_RECORDED_ON_AN_IPHONE) {
    const send = await sendRect(page);
    const { x, y } = miss.at(send);
    const landed = await page.evaluate(([px, py]) => {
      const el = document.elementFromPoint(px, py);
      return el ? `${el.tagName.toLowerCase()}.${el.getAttribute('class') ?? ''}` : 'nothing';
    }, [x, y] as const);
    expect(y, `${miss.name} falls below the app shell`).toBeLessThan(KEYBOARD_APP_HEIGHT_PX);
    await touchPress(page, [{ type: 'touchStart', x, y }, { type: 'touchEnd' }]);
    await page.waitForTimeout(300);
    expect(await promptBlurs(page), `a tap ${miss.name} (on ${landed}) blurred the prompt, which closes the iOS keyboard`).toBe(0);
    await expect(input, `a tap ${miss.name} (on ${landed}) moved focus off the prompt`).toBeFocused();
  }
  await expect(input, 'a near miss sent or cleared the draft').toHaveValue(draft);
}

test.describe('a tap that just misses Send keeps the keyboard up', () => {
  test.use({ viewport: { width: 402, height: 874 } });

  test('on a follow-up in a thread', async ({ page, browserName }) => {
    test.skip(!isMobileViewport(page), 'the keyboard is a phone concern');
    test.skip(browserName !== 'chromium', 'needs CDP touch injection');
    await assertHealthy(page);

    const suffix = randomUUID().slice(0, 8);
    const threadId = randomUUID();
    const title = `E2E Near Miss ${suffix}`;
    const now = new Date().toISOString();
    psql([
      `INSERT INTO thread_summaries (thread_id, title, source, last_activity, message_count, is_saved, has_response, status, archive_state, state, is_coding_agent, active_children_count, total_children_count, coding_agent_change_state, coding_agent_is_external_repo) VALUES ('${threadId}', '${title}', 'chat', '${now}', 1, false, true, 'idle', 'inbox', 'active', false, 0, 0, 'none', false)`,
      `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', 'MessageReceived', '{"text":"seed","mode":"human","channel":"chat"}'::jsonb, '${now}', 'thread', '${threadId}', '${threadId}')`,
      `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', 'ResponseGenerated', '{"text":"Seeded.","images":[]}'::jsonb, '${now}', 'thread', '${threadId}', '${threadId}')`,
    ].join(';\n'));

    try {
      await navigateToApp(page);
      await openThreadDrawer(page);
      await page.locator(`.thread-row:has-text("${title}")`).first().click();
      await ensureOnThreadPane(page);
      await waitForPaneAtRest(page);
      await expectNearMissesKeepTheKeyboard(page, `a follow-up ${suffix}`);
    } finally {
      psql([
        `DELETE FROM events WHERE aggregate_id = '${threadId}'`,
        `DELETE FROM thread_summaries WHERE thread_id = '${threadId}'`,
      ].join(';\n'));
    }
  });

  test('on the first message of a new chat', async ({ page, browserName }) => {
    test.skip(!isMobileViewport(page), 'the keyboard is a phone concern');
    test.skip(browserName !== 'chromium', 'needs CDP touch injection');
    await assertHealthy(page);
    await navigateToApp(page);
    await ensureOnThreadPane(page);
    await waitForPaneAtRest(page);
    await expectNearMissesKeepTheKeyboard(page, `a first message ${randomUUID().slice(0, 8)}`);
  });
});
