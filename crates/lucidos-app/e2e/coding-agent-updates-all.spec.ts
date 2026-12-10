import { expect, test } from './fixtures';
import type { CodingAgentUpdateStatus, CodingAgentVersion } from '../src/api/client/settings';
import { navigateToApp } from './helpers';

const agents: CodingAgentUpdateStatus[] = [
  {
    agent: 'claude-code', state: 'installed', source: 'managed', path: '/opt/claude',
    installed_version: '2.1.332', latest_version: '2.1.336', archive_size_bytes: 410_000_000,
    source_host: 'storage.googleapis.com', update_pending: true, skipped: false, provider_missing: false,
    last_error: null, check_error: null,
  },
  {
    agent: 'codex', state: 'installed', source: 'path', path: '/opt/codex',
    installed_version: '0.172.0', latest_version: '0.174.0', archive_size_bytes: 165_000_000,
    source_host: 'api.github.com', update_pending: true, skipped: false, provider_missing: false, last_error: null, check_error: null,
  },
  {
    agent: 'pi', state: 'installed', source: 'managed', path: '/opt/pi',
    installed_version: '0.78.0', latest_version: '0.79.0', archive_size_bytes: 36_000_000,
    source_host: 'api.github.com', update_pending: true, skipped: false, provider_missing: false,
    last_error: null, check_error: null,
  },
  {
    agent: 'copilot', state: 'installed', source: 'managed', path: '/opt/copilot',
    installed_version: '1.0.0', latest_version: '1.1.0', archive_size_bytes: 67_000_000,
    source_host: 'api.github.com', update_pending: true, skipped: false, provider_missing: false,
    last_error: null, check_error: null,
  },
];

test('shows an unclipped Updates popover', async ({ page, viewport, isMobile }, info) => {
  let available = agents;
  let targets: CodingAgentVersion[] = [];
  await page.route('**/api/v1/coding-agents/updates', (route) => route.fulfill({ json: available }));
  await page.route('**/api/v1/coding-agents/updates/skip', (route) => {
    targets = route.request().postDataJSON();
    available = available.map((agent) => ({ ...agent, skipped: true }));
    return route.fulfill({ status: 204 });
  });

  await navigateToApp(page);
  if (!isMobile) {
    await page.evaluate(() => {
      document.documentElement.style.setProperty('--titlebar-inset', '28px');
      document.documentElement.setAttribute('data-titlebar-overlay', '');
    });
  }
  const trigger = page.getByRole('button', { name: 'Coding agent updates' });
  await expect(trigger).toBeVisible();
  await expect(trigger).toContainText('4');
  await trigger.click();

  const popover = page.getByRole('dialog', { name: 'Updates', exact: true });
  await expect(popover).toBeVisible();
  await expect(page.locator('.overlay-layer').getByRole('dialog', { name: 'Updates', exact: true })).toBeVisible();
  await expect(popover).toContainText('2.1.332 → 2.1.336');
  await expect(popover).toContainText('0.172.0 → 0.174.0');
  await expect(popover).toContainText('0.78.0 → 0.79.0');
  await expect(popover).toContainText('1.0.0 → 1.1.0');
  await expect(popover).toContainText('Switches to managed');
  await expect(popover.getByRole('button', { name: 'Update all' })).toBeEnabled();
  await expect(popover.getByRole('button', { name: 'Skip Claude Code' })).toBeEnabled();
  await expect(popover.getByRole('button', { name: 'Update Claude Code' })).toBeEnabled();
  await expect(popover.getByRole('button', { name: 'Coding agent settings' })).toBeVisible();
  const box = await popover.boundingBox();
  expect(box).not.toBeNull();
  expect(box!.x).toBeGreaterThanOrEqual(0);
  expect(box!.x + box!.width).toBeLessThanOrEqual(viewport!.width);
  expect(box!.y).toBeGreaterThanOrEqual(0);
  expect(box!.y + box!.height).toBeLessThanOrEqual(viewport!.height);
  await page.screenshot({ path: info.outputPath('coding-agent-updates.png') });

  await page.keyboard.press('Escape');
  await expect(popover).toHaveCount(0);
  await trigger.click();
  await popover.getByRole('button', { name: 'Skip all' }).click();
  await expect(trigger).toHaveCount(0);
  expect(targets).toEqual([
    { agent: 'claude-code', version: '2.1.336' }, { agent: 'codex', version: '0.174.0' },
    { agent: 'pi', version: '0.79.0' }, { agent: 'copilot', version: '1.1.0' },
  ]);
});
