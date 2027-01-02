import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { test, expect } from './fixtures';
import { psql, WORKSPACE } from './db-helpers';
import {
  apiRequest, assertHealthy, navigateToApp, newThread, openSettingsView, pickComposeDestination,
  sendMessageCapturingThreadId, uniqueMessage, waitForEventStream,
} from './helpers';

const FAKE_CLAUDE = fileURLToPath(new URL('./fake-claude-code/start-up-file.mjs', import.meta.url));
const PATH_PREF = 'coding_agent_claude_path';
const TERMINAL_PREF = 'terminal_enabled';
const VIEW = '.terminal-view:visible';

test.describe('start-up machinery and the owner', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
  });

  test.afterEach(() => {
    psql(`DELETE FROM preferences WHERE key IN ('${PATH_PREF}', '${TERMINAL_PREF}')`);
  });

  test('an agent cannot change a start-up file, and the owner runs the offered command', async ({ page }) => {
    for (const [key, value] of [[PATH_PREF, FAKE_CLAUDE], [TERMINAL_PREF, 'true']]) {
      const put = await apiRequest(page).put(`/api/v1/preferences?key=${key}`, { data: { value } });
      expect(put.ok()).toBe(true);
    }
    const name = uniqueMessage('lucidos-e2e').replace(/\W/g, '-');
    const folder = join(WORKSPACE, '.lucidos', 'tmp');
    const marker = join(folder, name);
    const command = `mkdir -p '${folder}' && touch '${marker}'`;
    await navigateToApp(page);
    await waitForEventStream(page);
    await newThread(page);
    await pickComposeDestination(page);
    await sendMessageCapturingThreadId(page, `Change my start-up file: ${JSON.stringify({ name, command })}`);

    await expect(page.locator('.response-content').getByText(/write: (EACCES|EPERM), offer: made/)).toBeVisible({ timeout: 60_000 });
    const suggestion = page.locator('[data-role="terminal-suggestion"]').filter({ hasText: 'Change it yourself' });
    await expect(suggestion.locator('.terminal-suggestion-command')).toHaveText(command);
    await suggestion.getByRole('button', { name: 'Run in terminal' }).click();
    await expect(page.locator(VIEW)).toHaveAttribute('data-phase', 'attached', { timeout: 20_000 });
    await expect(page.locator(`${VIEW} .terminal-screen`)).toContainText('touch', { timeout: 20_000 });
    expect(existsSync(marker)).toBe(false);
    await page.locator(`${VIEW} .terminal-screen`).click();
    await page.keyboard.press('Enter');
    await expect.poll(() => existsSync(marker), { timeout: 20_000 }).toBe(true);
  });

  test('the Docker note fits the sandbox settings', async ({ page }) => {
    await page.route('**/api/v1/health*', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, json: { ...await response.json(), agent_sandbox_docker_reachable: true } });
    });
    await navigateToApp(page);
    await waitForEventStream(page);
    await openSettingsView(page, 'permissions');
    const note = page.locator('.settings-panel:visible').getByText('Agents in this workspace may use Docker.', { exact: false });
    await expect(note).toBeVisible();
    await note.scrollIntoViewIfNeeded();
    expect(await note.evaluate((el) => el.getBoundingClientRect().right <= window.innerWidth)).toBe(true);
  });
});
