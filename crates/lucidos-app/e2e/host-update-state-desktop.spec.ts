import { test, expect, CODING_AGENT_UPDATES_URL, withoutHostUpdates } from './fixtures';
import { navigateToApp } from './helpers';

const pendingOnHost = {
  agent: 'claude-code', state: 'installed', source: 'managed', path: '/opt/claude',
  installed_version: '2.1.332', latest_version: '2.1.336', archive_size_bytes: 1,
  source_host: 'example.invalid', update_pending: true, skipped: false, provider_missing: false,
  last_error: null, check_error: null,
};

test('a host with pending coding-agent updates does not put the Updates button in the header', async ({ page }) => {
  const masked = withoutHostUpdates([pendingOnHost]);
  expect(masked).toEqual([{ ...pendingOnHost, update_pending: false }]);
  await page.route(CODING_AGENT_UPDATES_URL, (route) => route.fulfill({ json: masked }));
  await navigateToApp(page);
  await expect(page.locator('.desktop-header .pane-header-brand')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Coding agent updates' })).toHaveCount(0);
});
