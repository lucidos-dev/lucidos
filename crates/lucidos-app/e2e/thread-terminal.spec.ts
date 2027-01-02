import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import {
  apiRequest, assertHealthy, focusedThreadId, navigateToApp, openSettingsView, sendMessage,
  uniqueMessage, waitForEventStream, waitForResponse,
} from './helpers';

const SWITCH = '/api/v1/preferences?key=terminal_enabled';
const TERMINAL_BUTTON = '.thread-terminal-button:visible';
const VIEW = '.terminal-view:visible';
const STATUS = `${VIEW} [data-role="terminal-status"]`;
const SCREEN = `${VIEW} .terminal-screen`;

async function clearSwitch(page: Page): Promise<void> {
  await apiRequest(page).delete(SWITCH);
}

async function startChatThread(page: Page): Promise<string> {
  await navigateToApp(page);
  await waitForEventStream(page);
  await sendMessage(page, `Say exactly: "${uniqueMessage('terminal')}"`);
  await waitForResponse(page);
  return focusedThreadId(page);
}

async function typeLine(page: Page, line: string): Promise<void> {
  await page.locator(SCREEN).click();
  await page.keyboard.type(line);
  await page.keyboard.press('Enter');
}

async function pasteText(page: Page, text: string): Promise<void> {
  await page.locator(`${VIEW} .xterm-helper-textarea`).evaluate((textarea, pasted) => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', pasted);
    textarea.dispatchEvent(new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true }));
  }, text);
}

test.describe('the thread terminal', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
  });

  test.afterEach(async ({ page }) => {
    await clearSwitch(page);
  });

  test('shows no entry point until the Developer switch is turned on', async ({ page }) => {
    await clearSwitch(page);
    await startChatThread(page);
    await expect(page.locator('.thread-view-header')).toBeVisible();
    await expect(page.locator(TERMINAL_BUTTON)).toHaveCount(0);

    await openSettingsView(page, 'developer');
    const toggle = page.locator('.settings-panel:visible [data-search-anchor="developer:terminal"] input[type="checkbox"]');
    await expect(toggle).not.toBeChecked();
    await toggle.click({ force: true });
    await page.getByRole('button', { name: 'Turn on' }).click();
    await expect(toggle).toBeChecked();
    await expect(page.locator(TERMINAL_BUTTON)).toHaveCount(1);
  });

  test('runs a command, survives a reload, and ends when the thread is archived', async ({ page }) => {
    const put = await apiRequest(page).put(SWITCH, { data: { value: 'true' } });
    expect(put.ok()).toBe(true);
    const threadId = await startChatThread(page);

    await page.locator(TERMINAL_BUTTON).click();
    await expect(page.locator(VIEW)).toHaveAttribute('data-phase', 'attached', { timeout: 20_000 });
    await expect(page.locator(STATUS)).toHaveCount(0);

    await typeLine(page, 'echo "marker-$((6*7))"; pwd');
    await expect(page.locator(SCREEN)).toContainText('marker-42', { timeout: 10_000 });

    await page.reload();
    await waitForEventStream(page);
    if (!(await page.locator(SCREEN).isVisible())) await page.locator(TERMINAL_BUTTON).click();
    await expect(page.locator(VIEW)).toHaveAttribute('data-phase', 'attached', { timeout: 20_000 });
    await expect(page.locator(SCREEN)).toContainText('marker-42');

    const archived = await apiRequest(page).post('/api/v1/threads/archive', { data: { thread_id: threadId } });
    expect(archived.ok()).toBe(true);
    await expect(page.locator(STATUS)).toContainText('Shell ended.', { timeout: 20_000 });
    await expect(page.locator('.terminal-view:visible .terminal-exit-cause')).toContainText('archived');
    await expect(page.locator(SCREEN)).toBeHidden();
  });

  test('takes a paste over one frame, and Ctrl-C drops a paste that waits', async ({ page }) => {
    const put = await apiRequest(page).put(SWITCH, { data: { value: 'true' } });
    expect(put.ok()).toBe(true);
    await startChatThread(page);
    await page.locator(TERMINAL_BUTTON).click();
    await expect(page.locator(VIEW)).toHaveAttribute('data-phase', 'attached', { timeout: 20_000 });

    await typeLine(page, 'echo "reading-$((6*7))"; wc -c; echo "counted-$((6*7))"');
    await expect(page.locator(SCREEN)).toContainText('reading-42', { timeout: 10_000 });
    const line = `${'x'.repeat(99)}\n`;
    await pasteText(page, line.repeat(1000));
    await page.keyboard.press('Control+d');
    await expect(page.locator(SCREEN)).toContainText('100000', { timeout: 20_000 });
    await expect(page.locator(SCREEN)).toContainText('counted-42');

    await typeLine(page, 'clear; echo "sleeping-$((6*7))"; sleep 100');
    await expect(page.locator(SCREEN)).toContainText('sleeping-42', { timeout: 10_000 });
    await pasteText(page, 'echo "leaked-$((6*7))"\n'.repeat(4000));
    await page.keyboard.press('Control+c');
    await typeLine(page, 'clear; echo "back-$((6*7))"');
    await expect(page.locator(SCREEN)).toContainText('back-42', { timeout: 10_000 });
    await expect(page.locator(SCREEN)).not.toContainText('leaked-42');
    await expect(page.locator(VIEW)).toHaveAttribute('data-phase', 'attached');
  });

  test('turning the switch off ends an open pane', async ({ page }) => {
    const put = await apiRequest(page).put(SWITCH, { data: { value: 'true' } });
    expect(put.ok()).toBe(true);
    await startChatThread(page);
    await page.locator(TERMINAL_BUTTON).click();
    await expect(page.locator(VIEW)).toHaveAttribute('data-phase', 'attached', { timeout: 20_000 });

    await clearSwitch(page);
    await expect(page.locator(STATUS)).toContainText('Terminal is off.', { timeout: 20_000 });
    await expect(page.getByRole('button', { name: 'Open Settings' })).toBeVisible();
  });
});
