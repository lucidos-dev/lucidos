import { createCipheriv, createHash, randomBytes } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { mkdir, symlink, writeFile } from 'node:fs/promises';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import {
  copilotRoot,
  copilotRow,
  expect,
  fakeCopilot,
  setCopilotOverride,
  setCopilotProviderReady,
  test,
  withCopilotArchiveServer,
} from './copilot-fixture';
import type { Page } from './fixtures';
import { getDbName, psql } from './db-helpers';
import {
  navigateToApp,
  newThread,
  openSettingsView,
  pickComposeDestination,
  sendFollowUp,
  sendMessageCapturingThreadId,
} from './helpers';

const COPILOT_OAUTH_COLUMN = 'github_copilot_accounts.oauth_token';
const COPILOT_PATH_PREF = '/api/v1/preferences?key=coding_agent_copilot_path';
const COPILOT_LADDER_PREF = '/api/v1/preferences?key=intelligence_ladder_copilot';

function readWorkspaceSecretKey(): Buffer {
  const moved = process.env.LUCIDOS_PRIVATE_DIR;
  const home = join(homedir(), '.lucidos');
  const legacyDir = join(home, 'secret-keys');
  const keyDir = moved
    ? join(moved, 'secret-keys')
    : existsSync(legacyDir)
      ? legacyDir
      : join(home, 'private', 'secret-keys');
  const keyPath = join(keyDir, `${getDbName()}.key`);
  const keyBytes = Buffer.from(readFileSync(keyPath, 'utf8').trim(), 'base64');
  if (keyBytes.length !== 32) {
    throw new Error(`Expected 32-byte workspace secret key at ${keyPath}, got ${keyBytes.length}`);
  }
  return keyBytes;
}

function sealWorkspaceSecret(column: string, plain: string): string {
  const keyBytes = readWorkspaceSecretKey();
  const keyId = createHash('sha256').update(keyBytes).digest().subarray(0, 8).toString('hex');
  const nonce = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', keyBytes, nonce);
  cipher.setAAD(Buffer.from(column, 'utf8'));
  const ciphertext = Buffer.concat([cipher.update(plain, 'utf8'), cipher.final(), cipher.getAuthTag()]);
  const body = Buffer.concat([nonce, ciphertext]);
  return `lsec1:${keyId}:${body.toString('base64')}`;
}

function copilotAccountCount(): number {
  const out = psql('SELECT COUNT(*) FROM github_copilot_accounts');
  return Number.parseInt(out, 10) || 0;
}

async function withSeededCopilotAccount<T>(run: () => Promise<T>): Promise<T> {
  const hadAccount = copilotAccountCount() > 0;
  if (!hadAccount) {
    const sealed = sealWorkspaceSecret(COPILOT_OAUTH_COLUMN, 'gho_e2e_fake_copilot_token');
    psql(
      `INSERT INTO github_copilot_accounts (singleton, enterprise_domain, github_login, oauth_token, signed_in_at, updated_at) ` +
        `VALUES (TRUE, NULL, 'octocat', '${sealed}', NOW(), NOW()) ` +
        `ON CONFLICT (singleton) DO UPDATE SET oauth_token = EXCLUDED.oauth_token, github_login = EXCLUDED.github_login, updated_at = NOW()`,
    );
  }
  try {
    return await run();
  } finally {
    if (!hadAccount) {
      psql("DELETE FROM github_copilot_accounts WHERE github_login = 'octocat'");
    }
  }
}

test('Copilot Settings shows download errors, broken override auto-expand and valid override', async ({
  page,
  request,
}) => {
  let unavailable = true;
  await withCopilotArchiveServer(
    (_req, res) => {
      if (unavailable) res.writeHead(503).end();
      else res.writeHead(200).end('wrong archive');
    },
    'wrong archive'.length,
    async () => {
      await navigateToApp(page);
      await openSettingsView(page, 'coding-agents');
      const row = copilotRow(page);
      const binaries = page.locator('.settings-section').filter({
        has: page.getByRole('button', { name: 'About Binaries', exact: true }),
      });
      for (const name of ['Claude Code', 'Codex', 'Pi', 'Copilot']) {
        await expect(binaries.getByText(name, { exact: true })).toBeVisible();
      }
      await expect(row.getByRole('status')).toHaveText('Not installed');

      await row.getByRole('button', { name: 'Install', exact: true }).click();
      await expect(row.getByRole('alert')).toContainText('503');
      const retry = row.getByRole('button', { name: 'Retry', exact: true });
      await expect(retry).toBeVisible();
      unavailable = false;
      await retry.click();
      await expect(row.getByRole('alert')).toContainText('SHA-256 mismatch');

      const brokenPath = resolve(copilotRoot, 'missing-copilot');
      expect((await request.put(COPILOT_PATH_PREF, { data: { value: brokenPath } })).ok()).toBeTruthy();
      await openSettingsView(page, 'providers');
      await openSettingsView(page, 'coding-agents');
      const overrideToggle = row.getByRole('button', { name: 'Use my own copilot binary' });
      await expect(overrideToggle).toHaveAttribute('aria-expanded', 'true');
      await expect(row.getByRole('alert')).toContainText('coding_agent_copilot_path');

      await row.getByRole('textbox', { name: 'Copilot binary path' }).fill(fakeCopilot);
      await row.getByRole('button', { name: 'Save', exact: true }).click();
      await expect(row.getByRole('status')).toContainText('Unmanaged binary');
      await expect(row.getByRole('status')).toContainText(/v\d+\.\d+\.\d+/);
    },
  );
});

test('Copilot Settings shows Managed by Lucidos and removes without signing out the provider', async ({
  page,
  request,
}) => {
  await withSeededCopilotAccount(async () => {
    const version = '0.0.1';
    const relativeTree = `releases/${version}/copilot`;
    const tree = resolve(copilotRoot, relativeTree);
    await mkdir(tree, { recursive: true });
    await writeFile(resolve(tree, 'copilot'), '#!/bin/sh\necho 0.0.1\n', { mode: 0o755 });
    await writeFile(resolve(tree, '../receipt.json'), JSON.stringify({ version, sha256: '0'.repeat(64) }));
    await symlink(relativeTree, resolve(copilotRoot, 'current'));
    await mkdir(resolve(copilotRoot, 'profiles'), { recursive: true });

    await navigateToApp(page);
    await openSettingsView(page, 'coding-agents');
    const row = copilotRow(page);
    await expect(row.getByRole('status')).toContainText(`v${version}`);
    await expect(row.getByRole('status')).toContainText('Managed by Lucidos');

    await row.getByRole('button', { name: 'Remove', exact: true }).click();
    await expect(row.getByRole('status')).toContainText('Not installed');
    expect(existsSync(resolve(copilotRoot, 'profiles'))).toBe(false);
    expect(copilotAccountCount()).toBeGreaterThan(0);
  });
});

test('Copilot Settings links to GitHub Copilot provider setup when not signed in', async ({ page }) => {
  await setCopilotProviderReady(false);
  await navigateToApp(page);
  await openSettingsView(page, 'coding-agents');
  const row = copilotRow(page);
  await expect(row.getByRole('status')).toContainText('Copilot needs GitHub Copilot sign-in');
  await row.getByRole('button', { name: 'Sign in to GitHub Copilot' }).click();
  await expect(page.locator('[data-search-anchor="providers:github-copilot"]:visible')).toBeVisible();
});

test('Copilot Settings offers retry for an interrupted install', async ({ page }) => {
  await writeFile(resolve(copilotRoot, 'attempt.json'), JSON.stringify({ in_progress: true, error: null }));
  await navigateToApp(page);
  await openSettingsView(page, 'coding-agents');
  const row = copilotRow(page);
  await expect(row.getByRole('status')).toContainText('Not installed');
  await expect(row.getByRole('alert')).toContainText('installation was interrupted');
  await expect(row.getByRole('button', { name: 'Retry', exact: true })).toBeVisible();
});

test('Copilot runs a Fusion turn with tier selection, unregistered usage, bash tool, and question card', async ({
  page,
  request,
}) => {
  test.setTimeout(180_000);
  const grants = '/api/v1/cc-allowed-tools';
  const snapshot = await request.get(grants);
  expect(snapshot.ok()).toBeTruthy();
  const { contents } = await snapshot.json();
  const preferences = await request.get('/api/v1/preferences');
  expect(preferences.ok()).toBeTruthy();
  const defaultAgent = (await preferences.json()).preferences.coding_agent_default;
  const agentPreference = '/api/v1/preferences?key=coding_agent_default';
  let threadId: string | undefined;

  await withSeededCopilotAccount(async () => {
    try {
      expect((await request.put(grants, { data: { contents: '' } })).ok()).toBeTruthy();
      expect(
        (
          await request.put(COPILOT_LADDER_PREF, {
            data: { value: 'fusion=medium, fusion=high, fusion=max' },
          })
        ).ok(),
      ).toBeTruthy();
      await navigateToApp(page);
      await openSettingsView(page, 'coding-agents');
      await setCopilotOverride(copilotRow(page));

      await newThread(page);
      await pickComposeDestination(page);
      await page
        .locator('.compose-coding-agent-pills button.coding-agent-pill:visible', { hasText: 'Copilot' })
        .click();
      await page
        .getByRole('button', { name: /Choose model and effort|Model and effort:.*Choose another/ })
        .click();

      const items = page.locator('.control-item:visible');
      await expect(items.filter({ hasText: 'Copilot Fusion · Standard' }).first()).toBeVisible();
      await expect(items.filter({ hasText: 'Copilot Fusion · High' }).first()).toBeVisible();
      await expect(items.filter({ hasText: 'Copilot Fusion · Max' }).first()).toBeVisible();
      await items.filter({ hasText: 'Copilot Fusion · High' }).first().click();

      const reply = page.locator('.response-content:visible');
      threadId = await sendMessageCapturingThreadId(page, '[copilot:fusion-unregistered]');
      await expect(reply.getByText('Fusion orchestration complete.', { exact: true })).toBeVisible({
        timeout: 45_000,
      });

      await expect
        .poll(async () => {
          const response = await request.get(`/api/v1/threads/${threadId}/events?include_context=true`);
          if (!response.ok()) return { hasReasoning: false, hasUnregisteredUsage: false };
          const body = await response.json();
          const events: Array<{
            event_type?: string;
            payload?: {
              text?: string;
              model?: string;
              usage?: { reported_cost_micro_usd?: number };
            };
          }> = Array.isArray(body) ? body : body.events ?? [];
          const hasReasoning = events.some(
            (event) =>
              event.event_type === 'CodingAgentThoughtStreamed' &&
              (event.payload?.text ?? '').includes('Analyzing the request'),
          );
          const hasUnregisteredUsage = events.some(
            (event) =>
              event.event_type === 'ContextCaptured' &&
              event.payload?.model === 'MAI-Code-2' &&
              event.payload?.usage?.reported_cost_micro_usd === 15,
          );
          return { hasReasoning, hasUnregisteredUsage };
        })
        .toEqual({ hasReasoning: true, hasUnregisteredUsage: true });

      await sendFollowUp(page, '[copilot:bash]');
      await expect(reply.getByText('Tool succeeded.', { exact: true })).toBeVisible({ timeout: 30_000 });
      await expect
        .poll(async () => {
          const response = await request.get(`/api/v1/threads/${threadId}/events?include_context=true`);
          if (!response.ok()) return false;
          const body = await response.json();
          const events: Array<{ event_type?: string; payload?: { name?: string } }> = Array.isArray(body)
            ? body
            : body.events ?? [];
          return events.some(
            (event) =>
              event.event_type === 'CodingAgentToolResult' &&
              (event.payload?.name === 'bash' || event.payload?.name === 'Bash'),
          );
        })
        .toBe(true);

      await sendFollowUp(page, '[copilot:question]');
      const question = page
        .locator('.question-body:visible')
        .filter({ hasText: 'Which Fusion tier should we use?' });
      await question.getByRole('button', { name: 'Answer: High', exact: true }).click({ timeout: 30_000 });
      await expect(reply.getByText('User answered: High', { exact: true })).toBeVisible({
        timeout: 30_000,
      });

      await sendFollowUp(page, '[copilot:error]');
      await expect(page.getByText(/Copilot scripted failure/).first()).toBeVisible({ timeout: 30_000 });

      await openSettingsView(page, 'coding-agents');
      const row = copilotRow(page);
      const override = row.getByRole('button', { name: 'Use my own copilot binary' });
      if ((await override.getAttribute('aria-expanded')) === 'false') await override.click();
      await row.getByRole('button', { name: 'Clear', exact: true }).click();
      await expect(row.getByRole('status')).toContainText('Not installed');

      await newThread(page);
      await pickComposeDestination(page);
      const pills = page.locator('.compose-coding-agent-pills button.coding-agent-pill:visible');
      await expect(pills.filter({ hasText: 'Claude Code' })).toBeVisible();
      await expect(pills.filter({ hasText: /^Copilot$/ })).toHaveCount(0);
    } finally {
      try {
        if (threadId) {
          expect(
            (await request.post('/api/v1/threads/archive', { data: { thread_id: threadId } })).ok(),
          ).toBeTruthy();
        }
      } finally {
        const restored = await Promise.all([
          request.put(grants, { data: { contents } }),
          request.delete(COPILOT_LADDER_PREF),
          defaultAgent === undefined
            ? request.delete(agentPreference)
            : request.put(agentPreference, { data: { value: defaultAgent } }),
        ]);
        for (const response of restored) expect(response.ok()).toBeTruthy();
      }
    }
  });
});
