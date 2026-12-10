import { mkdir, rm, writeFile } from 'node:fs/promises';
import { isAbsolute, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { E2E_WORKSPACE } from './address';
import { test as base, expect } from './fixtures';
import type { Locator, Page } from './fixtures';

export { expect };

export const piRoot = resolve(E2E_WORKSPACE, '.lucidos/e2e-pi-install');
export const fakePi = fileURLToPath(new URL('./fake-pi/pi.mjs', import.meta.url));
const pathPreference = '/api/v1/preferences?key=coding_agent_pi_path';

async function removePiRoot(): Promise<void> {
  const inside = relative(E2E_WORKSPACE, piRoot);
  if (!inside || inside.startsWith('..') || isAbsolute(inside)) {
    throw new Error(`Pi fixture root "${piRoot}" is outside the e2e workspace "${E2E_WORKSPACE}"`);
  }
  await rm(piRoot, { recursive: true, force: true });
}

export const test = base.extend<{ piFixture: void }>({
  piFixture: [async ({ request }, use) => {
    await removePiRoot();
    await mkdir(piRoot);
    try {
      await writeFile(resolve(piRoot, 'fixture-provider-ready'), '');
      await use();
    } finally {
      try {
        expect((await request.delete(pathPreference)).ok()).toBeTruthy();
      } finally {
        await removePiRoot();
      }
    }
  }, { auto: true }],
});

export function piRow(page: Page): Locator {
  return page.locator('[data-search-anchor="coding-agents:pi"]');
}

export async function setPiOverride(row: Locator): Promise<void> {
  await row.getByRole('button', { name: 'Use my own pi binary' }).click();
  await row.getByRole('textbox', { name: 'Pi binary path' }).fill(fakePi);
  await row.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(row.getByRole('status')).toContainText('Unmanaged binary');
}
