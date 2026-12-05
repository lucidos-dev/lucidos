import { mkdir, rm, symlink, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { resolve } from 'node:path';
import { navigateToApp, openSettingsView } from './helpers';
import { expect, piRoot, piRow, setPiOverride, test } from './pi-fixture';

test('Pi Settings shows the pin, a failed download and an unmanaged override', async ({ page, request }) => {
  let unavailable = true;
  const server = createServer((_req, res) => {
    if (unavailable) res.writeHead(503).end();
    else res.writeHead(200).end('wrong archive');
  });
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  try {
    const address = server.address();
    if (!address || typeof address === 'string') throw new Error('Pi download stub has no TCP address');
    await writeFile(resolve(piRoot, 'fixture-source'), `http://127.0.0.1:${address.port}`);
    const status = await request.get('/api/v1/coding-agents/pi/status');
    expect(status.ok()).toBeTruthy();
    const { pinned_version, archive_size_bytes, source_host } = await status.json();

    await navigateToApp(page);
    await openSettingsView(page, 'coding-agents');
    const row = piRow(page);
    const binaries = page.locator('.settings-section').filter({
      has: page.getByRole('button', { name: 'About Binaries', exact: true }),
    });
    for (const name of ['Claude Code', 'Codex', 'Pi']) {
      await expect(binaries.getByText(name, { exact: true })).toBeVisible();
    }
    await expect(row.getByRole('status')).toHaveText(
      `Not installed · v${pinned_version} · ${Math.round(archive_size_bytes / 1_000_000)} MB · ${source_host}`,
    );

    await row.getByRole('button', { name: 'Install', exact: true }).click();
    await expect(row.getByRole('alert')).toContainText('503');
    const retry = row.getByRole('button', { name: 'Retry', exact: true });
    await expect(retry).toBeVisible();
    unavailable = false;
    await retry.click();
    await expect(row.getByRole('alert')).toContainText('SHA-256 mismatch');
    await setPiOverride(row);
  } finally {
    await new Promise<void>((done, reject) => server.close((error) => error ? reject(error) : done()));
  }
});

test('Pi Settings offers provider setup when no route is available', async ({ page }) => {
  await rm(resolve(piRoot, 'fixture-provider-ready'));
  await navigateToApp(page);
  await openSettingsView(page, 'coding-agents');
  const row = piRow(page);
  await expect(row.getByRole('status')).toHaveText('Pi needs a configured provider');
  await row.getByRole('button', { name: 'Set up a provider' }).click();
  await expect(page.locator('[data-search-anchor="providers:github-copilot"]:visible')).toBeVisible();
});

test('Pi Settings can remove a managed version with an update pending', async ({ page, request }) => {
  const status = await request.get('/api/v1/coding-agents/pi/status');
  expect(status.ok()).toBeTruthy();
  const { pinned_version } = await status.json();
  const version = '0.0.1';
  const relativeTree = `releases/${version}/pi`;
  const tree = resolve(piRoot, relativeTree);
  await mkdir(tree, { recursive: true });
  await writeFile(resolve(tree, 'pi'), '#!/bin/sh\n', { mode: 0o755 });
  await writeFile(resolve(tree, 'package.json'), JSON.stringify({ version }));
  await writeFile(resolve(tree, '../receipt.json'), JSON.stringify({ version, sha256: '0'.repeat(64) }));
  await symlink(relativeTree, resolve(piRoot, 'current'));

  await navigateToApp(page);
  await openSettingsView(page, 'coding-agents');
  const row = piRow(page);
  await expect(row.getByRole('status')).toContainText(`v${version}`);
  await expect(row.getByRole('status')).toContainText('Managed by Lucidos');
  await expect(row.getByRole('status')).toContainText(`Updates to v${pinned_version} on the next Pi turn`);
  await row.getByRole('button', { name: 'Remove', exact: true }).click();
  await expect(row.getByRole('status')).toContainText('Not installed');
});

test('Pi Settings offers retry for an interrupted install', async ({ page }) => {
  await writeFile(resolve(piRoot, 'attempt.json'), JSON.stringify({ in_progress: true, error: null }));
  await navigateToApp(page);
  await openSettingsView(page, 'coding-agents');
  const row = piRow(page);
  await expect(row.getByRole('status')).toContainText('Not installed');
  await expect(row.getByRole('alert')).toContainText('installation was interrupted');
  await expect(row.getByRole('button', { name: 'Retry', exact: true })).toBeVisible();
});
