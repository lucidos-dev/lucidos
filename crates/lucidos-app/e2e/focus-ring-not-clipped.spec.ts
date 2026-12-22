import { test, expect } from './fixtures';
import type { Page } from './fixtures';
import { assertHealthy, navigateToApp, openSettingsView, waitForEventStream } from './helpers';
import { formatClipped, walkFocusRings } from './focusRingClip';
import { servedAsRemoteWorkspace } from './remote-workspace-fixture';
import type { DeviceInfo } from '../src/api/types';

const CURRENT_DEVICE: DeviceInfo = {
  id: 'desktop', name: 'Lucidos desktop', pairing_label: null, user_agent: null, push_enabled: true,
  created_at: '2025-11-01T00:00:00Z', last_seen_at: '2026-01-02T00:00:00Z',
  access: { kind: 'paired-here', paired_at: '2025-11-01T00:00:00Z', last_seen_at: '2026-01-02T00:00:00Z', stale: false },
  standing: 'current', opened_in_workspace: true, revoke_via: { route: 'this-gateway', device_id: 'desktop' },
};

const SETTINGS_VIEWS = [
  'main', 'system', 'system-overview', 'providers', 'models', 'intelligence', 'appearance', 'memory', 'devices',
  'users', 'accounts', 'backup', 'coding-agents', 'locale', 'marketplaces', 'permissions',
  'mcp', 'keyboard-shortcuts', 'access', 'webhooks', 'event-hooks', 'environment-variables',
  'thread-queue', 'release-notices', 'debugging', 'communication-surfaces',
];

const SAMPLE_DIALOGS = [
  'Confirm, danger', 'Confirm, default', 'Thread wants to open', 'Prompt',
  'Cannot deliver', 'Applied, deferred', 'Not served yet',
];

async function settled(page: Page): Promise<void> {
  await expect(page.locator('.content-pane-body .settings-panel')).toBeVisible();
  await expect(page.locator('.content-pane-body .sk-bar')).toHaveCount(0, { timeout: 15_000 });
}

async function expectNoCutRings(page: Page, where: string, scope?: string): Promise<void> {
  const walk = await walkFocusRings(page, scope);
  expect(walk.checked, `${where}: the walk found no controls`).toBeGreaterThan(0);
  expect.soft(walk.notFocusVisible, `${where}: focused without :focus-visible`).toEqual([]);
  expect.soft(walk.clipped, `${where}:\n${formatClipped(walk.clipped)}`).toEqual([]);
}

test.describe('focus rings are never clipped', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
    await navigateToApp(page);
    await waitForEventStream(page);
  });

  test('on every settings page', async ({ page }) => {
    const paneText = () => page.locator('.content-pane-body').innerText();
    for (const view of SETTINGS_VIEWS) {
      const before = await paneText();
      await openSettingsView(page, view);
      await expect.poll(paneText, { message: `settings/${view} never rendered` }).not.toBe(before);
      await settled(page);
      await expectNoCutRings(page, `settings/${view}`);
      const overflowsSideways = await page.locator('.content-pane-body')
        .evaluate(el => el.scrollWidth > el.clientWidth);
      expect.soft(overflowsSideways, `settings/${view} scrolls sideways`).toBe(false);
    }
  });

  test('in the forms a settings row opens', async ({ page }) => {
    await openSettingsView(page, 'environment-variables');
    await settled(page);
    await page.locator('.list-row-add-card', { hasText: 'Add Environment Variable' }).click();
    await expectNoCutRings(page, 'environment variable form', '.repo-add-form');

    await openSettingsView(page, 'webhooks');
    await settled(page);
    await page.locator('.list-row-add-card', { hasText: 'Add Webhook' }).click();
    await page.locator('.accent-link', { hasText: 'This sender signs its deliveries' }).click();
    await expectNoCutRings(page, 'webhook form', '.list-row:has(.device-name-input)');
  });

  test('in every sample dialog', async ({ page }) => {
    await openSettingsView(page, 'communication-surfaces');
    await settled(page);
    const DIALOG = '[data-overlay-panel][aria-modal="true"]';
    const dialog = page.locator(DIALOG);
    for (const label of SAMPLE_DIALOGS) {
      await page.locator('.surfaces-sample-buttons .action-btn', { hasText: label }).click();
      await expect(dialog).toBeVisible();
      await expectNoCutRings(page, `dialog "${label}"`, DIALOG);
      await page.keyboard.press('Escape');
      await expect(dialog).toHaveCount(0);
    }
  });
});

test.describe('focus rings in a gateway-served workspace', () => {
  test('are never clipped in the device rename field', async ({ page }) => {
    await assertHealthy(page);
    await servedAsRemoteWorkspace(page, () => [CURRENT_DEVICE]);
    await navigateToApp(page);
    await waitForEventStream(page);
    await openSettingsView(page, 'devices');
    await settled(page);
    await page.getByRole('button', { name: `Actions for ${CURRENT_DEVICE.name}` }).click();
    await page.getByRole('menuitem', { name: 'Rename', exact: true }).click();
    await expect(page.locator('.device-current .device-name-input')).toBeFocused();
    await expectNoCutRings(page, 'device rename', '.device-current');
  });
});
