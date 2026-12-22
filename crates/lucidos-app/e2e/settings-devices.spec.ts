import type { DeviceInfo } from '../src/api/types';
import { test, expect, type Page } from './fixtures';
import { assertHealthy, navigateToApp, waitForEventStream } from './helpers';
import { DEVICE_DIRECTORY, manageApi, openDevicesFromSearch, SERVING_GATEWAY, SERVING_WORKSPACE_BASE, servedAsRemoteWorkspace } from './remote-workspace-fixture';

const observed = '2026-01-02T00:00:00.000229Z';
const longAgo = '2025-11-01T00:00:00Z';
const MANAGE = `**${manageApi(SERVING_GATEWAY)}`;
const SOURCE_EVENT = 'devices-fixture-event';

function device(id: string, name: string, extra: Partial<DeviceInfo>): DeviceInfo {
  return {
    id, name, pairing_label: null, user_agent: null, push_enabled: false,
    created_at: longAgo, last_seen_at: observed, ...extra,
  };
}

function paired(id: string, name: string, extra: Partial<DeviceInfo> = {}): DeviceInfo {
  return device(id, name, {
    access: { kind: 'paired-here', paired_at: longAgo, last_seen_at: observed, stale: false },
    standing: 'active', opened_in_workspace: true,
    revoke_via: { route: 'this-gateway', device_id: id }, ...extra,
  });
}

const current = paired('desktop', 'Lucidos desktop', {
  standing: 'current', description: 'Lucidos desktop app on macOS', approval: 'desktop-key', push_enabled: true,
});
const spareName = 'Spare iPhone';
const spare = paired('phone', spareName, { opened_in_workspace: false, approval: 'none' });

async function showDevices(page: Page) {
  await navigateToApp(page);
  await waitForEventStream(page);
  await openDevicesFromSearch(page);
}

async function rowAction(page: Page, name: string, action: string) {
  await page.getByRole('button', { name: `Actions for ${name}` }).click();
  await page.getByRole('menuitem', { name: action, exact: true }).click();
}

function directory(page: Page) {
  return page.locator('[data-search-anchor="devices:list"]');
}

function dialog(page: Page) {
  return page.getByRole('dialog').filter({ has: page.locator('[data-role="confirm-ok"]') });
}

test('shows the current device first and renames an unopened pairing in the same directory', async ({ page }) => {
  await assertHealthy(page);
  let rows = [spare, current, paired('tablet', 'Hall tablet', { approval: 'passkey' })];
  await servedAsRemoteWorkspace(page, () => rows);
  const duplicateReads: string[] = [];
  await page.route(`${MANAGE}/devices`, (route) => {
    duplicateReads.push(route.request().url());
    return route.fulfill({ json: [] });
  });
  await page.route(`${MANAGE}/devices/phone/name`, async (route) => {
    expect(route.request().method()).toBe('PUT');
    expect(route.request().postDataJSON()).toEqual({ name: 'Travel iPhone' });
    rows = rows.map((row) => row.id === 'phone' ? { ...row, name: 'Travel iPhone' } : row);
    await route.fulfill({ json: { success: true } });
  });
  await showDevices(page);
  const list = directory(page);
  const first = list.locator('.device-row').first();
  await expect(first).toContainText('Lucidos desktop');
  await expect(first).toContainText('This device');
  await expect(first).toContainText('Lucidos desktop app on macOS');
  await expect(first).toContainText('Active now');
  await expect(first).toContainText('Approves with the desktop key');
  await expect(list.getByText('Approves with a passkey')).toBeVisible();
  await expect(list.getByText('Devices with access', { exact: true })).toBeVisible();
  await expect(list.getByText(spareName, { exact: true })).toHaveCount(1);
  const row = list.locator('.device-row').filter({ hasText: spareName });
  await expect(row.getByText(/^Paired with cloud /)).toBeVisible();
  await expect(row.getByText('Not opened in this workspace yet')).toBeVisible();
  await expect(row.getByRole('checkbox', { name: `Push for ${spareName}` })).toBeDisabled();
  await expect(row.locator('[data-tooltip="Open Lucidos on that device to enable push"]')).toBeVisible();
  await expect(row.getByRole('button', { name: 'Set up' })).toHaveCount(0);
  await rowAction(page, spareName, 'Rename');
  const field = page.getByRole('textbox', { name: `Rename ${spareName}` });
  await field.fill('Travel iPhone');
  await field.press('Enter');
  await expect(list.getByText('Travel iPhone', { exact: true })).toBeVisible();
  await expect(list.getByRole('checkbox', { name: 'Push for Travel iPhone' })).toBeDisabled();
  expect(duplicateReads).toEqual([]);
});

test('offers approval setup on this device and cancels without a toast', async ({ page }) => {
  await assertHealthy(page);
  await servedAsRemoteWorkspace(page, () => [{ ...current, approval: 'none' }, spare]);
  const approval = '**/~/api/v1/auth/approval-keys';
  await page.route(`${approval}/status`, (route) => route.fulfill({ json: { enrolled: false, credential_ids: [] } }));
  await page.route(`${approval}/webauthn/enroll/options`, (route) => route.fulfill({ json: {
    challenge_id: 'setup-challenge', challenge: 'Zml4dHVyZQ', rp_id: new URL(route.request().url()).hostname,
    user_id: 'Zml4dHVyZQ', user_name: 'Fixture user', exclude_credentials: [],
  } }));
  await showDevices(page);
  const setup = directory(page).getByRole('button', { name: 'Set up' });
  await expect(setup).toHaveCount(1);
  await setup.click();
  const prompt = page.getByRole('dialog').filter({ hasText: "This device can't approve yet" });
  await expect(prompt.getByRole('button', { name: 'Use a code', exact: true })).toBeVisible();
  await prompt.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(prompt).toBeHidden();
  await expect(setup).toBeEnabled();
  await expect(page.getByText("Couldn't set up device approval", { exact: false })).toHaveCount(0);
});

test('uses the stale recheck and forgets only the displayed old records', async ({ page }) => {
  await assertHealthy(page);
  const stale = { kind: 'paired-here', paired_at: longAgo, last_seen_at: longAgo, stale: true } as const;
  let rows = [current,
    paired('stale', 'Spare laptop', { standing: 'stale', access: stale }),
    paired('returned', 'Returned phone', { standing: 'stale', access: stale }),
    device('relay:unrouted', 'Unrouted tablet', { standing: 'stale', access: {
      ...stale, kind: 'relayed', pairing_id: 'relay', pairing_label: 'Other gateway', native_id: 'unrouted',
    } }),
    device('old:one', 'Old phone', { standing: 'old', last_seen_at: '2026-01-02T00:00:00.000221Z' }),
    device('old:two', 'Old tablet', { standing: 'old' }),
    device('direct', 'Direct browser', { standing: 'unknown' }),
  ];
  await servedAsRemoteWorkspace(page, () => rows);
  const revocations: string[] = [];
  await page.route(`${MANAGE}/devices/**`, async (route) => {
    const path = new URL(route.request().url()).pathname.split('/devices/').at(-1);
    revocations.push(`${route.request().method()} ${path}`);
    if (path === 'returned/revoke-if-stale') {
      rows = rows.map((row) => row.id === 'returned' ? paired(row.id, 'Returned phone') : row);
      await route.fulfill({ status: 409, json: { reason_kind: 'device-active' } });
    } else if (path === 'stale/revoke-if-stale') {
      rows = rows.filter((row) => row.id !== 'stale');
      await route.fulfill({ status: 204 });
    } else await route.fulfill({ status: 405 });
  });
  await page.route(`${DEVICE_DIRECTORY}/old-records?*`, async (route) => {
    expect(route.request().method()).toBe('DELETE');
    expect(route.request().postDataJSON()).toEqual({ ids: ['old:one', 'old:two'] });
    expect(new URL(route.request().url()).searchParams.get('observed_at')).toBe(observed);
    rows = rows.filter((row) => row.id !== 'old:one');
    await route.fulfill({ json: { deleted: ['old:one'] } });
  });
  await showDevices(page);
  const staleFold = page.getByRole('button', { name: /^Not seen for 30 days/ });
  const oldFold = page.getByRole('button', { name: /^Old records/ });
  await expect(staleFold).toHaveAttribute('aria-expanded', 'false');
  await expect(oldFold).toHaveAttribute('aria-expanded', 'false');
  await staleFold.click();
  await expect(directory(page).getByText('Unrouted tablet', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Revoke all 2', exact: true }).click();
  await expect(dialog(page)).toContainText('Spare laptop, Returned phone');
  await expect(dialog(page)).not.toContainText('Unrouted tablet');
  await dialog(page).getByRole('button', { name: 'Revoke all 2', exact: true }).click();
  await expect(page.getByText('Revoked 1 of 2. Could not revoke Returned phone is active again')).toBeVisible();
  await expect(directory(page).getByText('Spare laptop', { exact: true })).toHaveCount(0);
  await expect(directory(page).getByText('Returned phone', { exact: true })).toBeVisible();
  expect(revocations).toEqual(['POST stale/revoke-if-stale', 'POST returned/revoke-if-stale']);

  await oldFold.click();
  await expect(directory(page).getByText('Old phone', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Forget all', exact: true }).click();
  await expect(dialog(page)).toContainText('Their push and preferences in this workspace go too.');
  await dialog(page).getByRole('button', { name: 'Forget all', exact: true }).click();
  await expect(page.getByText('Forgot 1 of 2 old records. The rest are no longer old or have changed.')).toBeVisible();
  await expect(directory(page).getByText('Old phone', { exact: true })).toHaveCount(0);
  await expect(directory(page).getByText('Old tablet', { exact: true })).toBeVisible();
  await expect(directory(page).getByText('Direct browser', { exact: true })).toBeVisible();
});

test('revoke sends the opaque target and refreshes Devices in an observing tab', async ({ page, context }) => {
  await assertHealthy(page);
  const observer = page;
  const revoker = await context.newPage();
  let rows = [current, paired('directory:phone', spareName, {
    revoke_via: { route: 'caller-home', device_id: 'native:phone' }, access: {
      kind: 'relayed', pairing_id: 'relay', pairing_label: 'Home', native_id: 'native:phone', last_seen_at: observed, stale: false,
    },
  })];
  await Promise.all([observer, revoker].map((tab) => servedAsRemoteWorkspace(tab, () => rows)));
  await observer.addInitScript(({ event, stream }) => {
    let source: EventSource | undefined;
    const Native = window.EventSource;
    window.EventSource = class extends Native {
      constructor(url: string | URL, options?: EventSourceInit) {
        super(url, options);
        if (new URL(url, location.origin).pathname === stream) source = this;
      }
    };
    window.addEventListener(event, () => {
      if (!source || source.readyState !== Native.OPEN) throw new Error('Observer stream is not open');
      const frame = JSON.stringify({ type: 'DeviceAccessChanged', data: null });
      source.dispatchEvent(new MessageEvent('message', { data: frame }));
    });
  }, { event: SOURCE_EVENT, stream: `${SERVING_WORKSPACE_BASE}/api/v1/events` });
  await revoker.route('**/~/api/v1/auth/devices/native%3Aphone', async (route) => {
    expect(route.request().method()).toBe('DELETE');
    rows = [current];
    await observer.evaluate((event) => window.dispatchEvent(new Event(event)), SOURCE_EVENT);
    await route.fulfill({ status: 204 });
  });
  await showDevices(observer);
  await expect(directory(observer).getByText(spareName, { exact: true })).toBeVisible();
  await showDevices(revoker);
  await rowAction(revoker, spareName, 'Revoke access');
  await expect(dialog(revoker)).toContainText(`Its notifications from this workspace stop once ${SERVING_GATEWAY} hears about it.`);
  const liveRead = observer.waitForRequest(DEVICE_DIRECTORY);
  await dialog(revoker).getByRole('button', { name: 'Revoke', exact: true }).click();
  await liveRead;
  await expect(revoker.getByText(`${spareName} can no longer reach this workspace`)).toBeVisible();
  await expect(directory(observer).getByText(spareName, { exact: true })).toHaveCount(0);
  await expect(directory(observer).getByText('This device', { exact: true })).toBeVisible();
});

test('wraps device facts at phone width without pushing the controls off the row', async ({ page }, info) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await assertHealthy(page);
  await servedAsRemoteWorkspace(page, () => [current, spare]);
  await showDevices(page);
  const row = directory(page).locator('.device-current');
  const menu = row.getByRole('button', { name: 'Actions for Lucidos desktop' });
  await expect(menu).toBeInViewport();
  const geometry = await row.evaluate((element) => {
    const rect = (selector: string) => element.querySelector(selector)!.getBoundingClientRect();
    return {
      wrap: rect('.list-row-details span:last-child').top > rect('.list-row-details span:first-child').top,
      controlsFit: rect('.toggle-switch').right <= rect('.row-icon').left
        && rect('.row-icon').right <= element.getBoundingClientRect().right,
    };
  });
  expect(geometry).toEqual({ wrap: true, controlsFit: true });
  await info.attach('devices-phone', { body: await directory(page).screenshot(), contentType: 'image/png' });
  await menu.click();
  await expect(page.getByRole('menuitem', { name: 'Revoke access' })).toBeInViewport();
});
