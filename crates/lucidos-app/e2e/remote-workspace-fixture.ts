import type { DeviceInfo } from '../src/api/types';
import { expect, type Page } from './fixtures';
import { withDeviceStamp } from './harnessStamp';
import { patchBootstrap } from './helpers';

export const SERVING_GATEWAY = 'cloud';
export const SERVING_WORKSPACE_BASE = `/notes@${SERVING_GATEWAY}`;
export const REMOTE_GATEWAYS_API = '/~/api/v1/remote-gateways';
export const DEVICE_DIRECTORY = `**${SERVING_WORKSPACE_BASE}/api/v1/devices`;

export function manageApi(gateway: string): string {
  return `${REMOTE_GATEWAYS_API}/${gateway}/manage`;
}

export async function servedAsRemoteWorkspace(page: Page, rows: () => DeviceInfo[]): Promise<void> {
  await patchBootstrap(page, () => ({ devices: { data: { devices: rows() } } }));
  await page.route('**/*', async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (request.isNavigationRequest() && url.pathname === '/') {
      const response = await route.fetch();
      const html = (await response.text()).replace(/<base\s[^>]*>/g, '');
      await route.fulfill({ response, body: html.replace('<head>', `<head><base href="${SERVING_WORKSPACE_BASE}/">`) });
    } else if (url.pathname.startsWith(`${SERVING_WORKSPACE_BASE}/`)) {
      url.pathname = url.pathname.slice(SERVING_WORKSPACE_BASE.length);
      await route.fallback({ url: url.toString(), headers: withDeviceStamp(await request.allHeaders()) });
    } else await route.fallback();
  });
  await page.route(`**${REMOTE_GATEWAYS_API}`, (route) => route.fulfill({ json: [{ name: SERVING_GATEWAY }] }));
  await page.route(`**${manageApi(SERVING_GATEWAY)}/users`, (route) => route.fulfill({ json: { users: [], relayed: [] } }));
  await page.route('**/~/api/v1/auth/session', (route) => route.fulfill({ json: { paired: true } }));
  await page.route(DEVICE_DIRECTORY, (route) => route.fulfill({ json: { devices: rows() } }));
}

export async function openDevicesFromSearch(page: Page): Promise<void> {
  await page.keyboard.press('ControlOrMeta+k');
  const input = page.locator('.search-everywhere-input');
  await expect(input).toBeVisible();
  await input.fill('Paired devices');
  await page.locator('.search-everywhere-result').filter({ hasText: 'Paired devices' }).first().click();
}
