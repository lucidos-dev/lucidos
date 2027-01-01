import { mkdir, rm, writeFile } from 'node:fs/promises';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { isAbsolute, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { E2E_WORKSPACE } from './address';
import { test as base, expect } from './fixtures';
import type { Locator, Page } from './fixtures';

export { expect };

export const copilotRoot = resolve(E2E_WORKSPACE, '.lucidos/e2e-copilot-install');
export const fakeCopilot = fileURLToPath(new URL('./fake-copilot/copilot.mjs', import.meta.url));
const pathPreference = '/api/v1/preferences?key=coding_agent_copilot_path';
const providerReadyFile = resolve(copilotRoot, 'fixture-provider-ready');
const sourceOverrideFile = resolve(copilotRoot, 'fixture-source');

async function removeCopilotRoot(): Promise<void> {
  const inside = relative(E2E_WORKSPACE, copilotRoot);
  if (!inside || inside.startsWith('..') || isAbsolute(inside)) {
    throw new Error(
      `Copilot fixture root "${copilotRoot}" is outside the e2e workspace "${E2E_WORKSPACE}"`,
    );
  }
  await rm(copilotRoot, { recursive: true, force: true });
}

export async function setCopilotProviderReady(ready: boolean): Promise<void> {
  if (ready) {
    await writeFile(providerReadyFile, '');
  } else {
    await rm(providerReadyFile, { force: true });
  }
}

export async function withCopilotArchiveServer<T>(
  handler: (req: IncomingMessage, res: ServerResponse) => void,
  sizeBytes: number,
  run: () => Promise<T>,
): Promise<T> {
  const server = createServer(handler);
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  try {
    const address = server.address();
    if (!address || typeof address === 'string') {
      throw new Error('Copilot archive stub has no TCP address');
    }
    const baseUrl = `http://127.0.0.1:${address.port}`;
    await writeFile(sourceOverrideFile, JSON.stringify({
      url: baseUrl, version: '1.2.3', sha256: '0'.repeat(64), size_bytes: sizeBytes,
    }));
    return await run();
  } finally {
    await rm(sourceOverrideFile, { force: true });
    await new Promise<void>((done, reject) =>
      server.close((error) => (error ? reject(error) : done())),
    );
  }
}

export const test = base.extend<{ copilotFixture: void }>({
  copilotFixture: [
    async ({ request }, use) => {
      await removeCopilotRoot();
      await mkdir(copilotRoot);
      try {
        await writeFile(providerReadyFile, '');
        await use();
      } finally {
        try {
          expect((await request.delete(pathPreference)).ok()).toBeTruthy();
        } finally {
          await removeCopilotRoot();
        }
      }
    },
    { auto: true },
  ],
});

export function copilotRow(page: Page): Locator {
  return page.locator('[data-search-anchor="coding-agents:copilot"]');
}

export async function setCopilotOverride(
  row: Locator,
  binaryPath: string = fakeCopilot,
): Promise<void> {
  await row.getByRole('button', { name: 'Use my own copilot binary' }).click();
  await row.getByRole('textbox', { name: 'Copilot binary path' }).fill(binaryPath);
  await row.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(row.getByRole('status')).toContainText('Unmanaged binary');
}
