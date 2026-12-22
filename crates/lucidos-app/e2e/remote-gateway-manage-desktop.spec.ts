import { test, expect } from './fixtures';
import { assertHealthy, navigateToApp } from './helpers';
import { manageApi, openDevicesFromSearch, REMOTE_GATEWAYS_API, SERVING_GATEWAY, servedAsRemoteWorkspace } from './remote-workspace-fixture';

const OFFICE = 'office';
const OFFICE_ID = 'office-gateway-id';
const MANAGE = `**${manageApi(OFFICE)}`;
const laptop = { id: 'b1', label: 'Office laptop', paired_at: '2026-01-01T00:00:00Z' };

for (const granted of [true, false]) {
  test(granted ? 'a relayed device can be revoked through its home gateway pill'
    : 'a relayed device links to the grant refusal on its home gateway pill', async ({ page }) => {
    await assertHealthy(page);
    await servedAsRemoteWorkspace(page, () => [{
      id: 'relay:b1', name: laptop.label, pairing_label: null, user_agent: null, push_enabled: false,
      created_at: laptop.paired_at, last_seen_at: laptop.paired_at, standing: 'active',
      access: {
        kind: 'relayed', pairing_id: 'relay', pairing_label: 'Office network', native_id: laptop.id,
        last_seen_at: laptop.paired_at, stale: false,
      },
      revoke_via: { route: 'remote', device_id: laptop.id, home_gateway_id: OFFICE_ID },
    }]);
    await page.route(`**${REMOTE_GATEWAYS_API}`, (route) => route.fulfill({ json: [
      { name: SERVING_GATEWAY }, { name: OFFICE, gateway_id: OFFICE_ID },
    ] }));
    const revoked: string[] = [];
    let devices = [laptop];
    if (granted) {
      await page.route(`${MANAGE}/devices`, (route) => route.fulfill({ json: devices }));
      await page.route(`${MANAGE}/users`, (route) => route.fulfill({ json: { users: [], relayed: [] } }));
      await page.route(`${MANAGE}/devices/${laptop.id}`, async (route) => {
        revoked.push(route.request().method());
        devices = [];
        await route.fulfill({ status: 204 });
      });
    } else {
      const refusal = { error: 'not granted', reason_kind: 'manage-not-granted' };
      await page.route(`${MANAGE}/**`, (route) => route.fulfill({ status: 403, json: refusal }));
    }
    await navigateToApp(page);
    await openDevicesFromSearch(page);
    await expect(page.getByText('Paired with Office network', { exact: true })).toBeVisible();
    await page.getByRole('button', { name: `Actions for ${laptop.label}` }).click();
    await page.getByRole('menuitem', { name: `Manage on ${OFFICE}` }).click();
    const section = page.locator('.settings-section').filter({ hasText: `On ${OFFICE}` });
    if (granted) {
      await section.getByRole('button', { name: `Actions for ${laptop.label}` }).click();
      await page.getByRole('menuitem', { name: 'Revoke access' }).click();
      await page.getByRole('dialog').getByRole('button', { name: 'Revoke', exact: true }).click();
      await expect(section.getByText(`No device is paired with ${OFFICE} itself.`)).toBeVisible();
      expect(revoked).toEqual(['DELETE']);
    } else {
      await expect(section.locator('[data-role="manage-not-granted"]')).toContainText('Under Paired gateways, turn on Users & devices');
    }
  });
}
