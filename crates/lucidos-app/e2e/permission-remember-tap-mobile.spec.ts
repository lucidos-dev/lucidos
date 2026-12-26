import { test, expect, request as pwRequest } from './fixtures';
import { navigateToApp, assertHealthy, openThreadDrawer, ensureOnThreadPane, getBaseUrl, setDevicePreference, waitForEventStream } from './helpers';
import { psql } from './db-helpers';
import { randomUUID } from 'crypto';
import type { Page } from '@playwright/test';

const UI_SCALE = '112.5';
const UI_SCALE_ROOT_PX = '18px';

async function setUiScale(page: Page): Promise<void> {
  await waitForEventStream(page);
  await setDevicePreference(page, 'ui-scale', UI_SCALE);
  await expect
    .poll(() => page.evaluate(() => getComputedStyle(document.documentElement).fontSize),
      { timeout: 10_000, message: `the root never settled at ui-scale ${UI_SCALE}%` })
    .toBe(UI_SCALE_ROOT_PX);
}

test('a tapped Always allow in the Remember menu stores its grant at ui-scale 112.5%', async ({ page }) => {
  await assertHealthy(page);

  const suffix = randomUUID().slice(0, 8);
  const threadId = randomUUID();
  const now = new Date().toISOString();
  const title = `CC Remember Tap E2E ${suffix}`;
  const command = `env E2E_REMEMBER_TAP=${suffix} python3 -B /tmp/e2e-remember-${suffix}/stage.py stage 3 --full`;

  psql([
    `INSERT INTO thread_summaries (thread_id, title, source, last_activity, message_count, is_saved, has_response, status, archive_state, is_coding_agent, active_children_count) VALUES ('${threadId}', '${title}', 'claude_code', '${now}', 1, false, false, 'running', 'inbox', true, 0)`,
    `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', 'MessageReceived', '{"text":"stage it","channel":"claude_code"}'::jsonb, '${now}', 'thread', '${threadId}', '${threadId}')`,
    `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', 'SessionStarted', '{"session_id":"sess-remember-${suffix}","coding_agent":"claude-code"}'::jsonb, '${now}', 'thread', '${threadId}', '${threadId}')`,
  ].join(';\n'));

  const apiContext = await pwRequest.newContext({ baseURL: getBaseUrl(), ignoreHTTPSErrors: true });
  const snapshotResp = await apiContext.get('/api/v1/cc-allowed-tools');
  expect(snapshotResp.status()).toBe(200);
  const snapshot = (await snapshotResp.json()).contents as string;
  await apiContext.put('/api/v1/cc-allowed-tools', { data: { contents: '' } });
  let promptResponse: Promise<Awaited<ReturnType<typeof apiContext.post>>> | undefined;

  try {
    await navigateToApp(page);
    await setUiScale(page);
    await openThreadDrawer(page);
    const row = page.locator(`.thread-row:has-text("${title}")`).first();
    await expect(row).toBeVisible({ timeout: 10_000 });
    await row.tap();
    await ensureOnThreadPane(page);

    promptResponse = apiContext.post('/api/v1/internal/permission-prompt', {
      data: { thread_id: threadId, tool_use_id: `tu-remember-${suffix}`, tool_name: 'Bash', input: { command } },
      timeout: 0,
    });

    const body = page
      .locator('.initiator-panel-lucidos:visible:has(.permission-body) .initiator-body .permission-body')
      .first();
    await expect(body).toBeVisible({ timeout: 15_000 });

    await body.locator('button.permission-remember').tap();
    const always = page.getByRole('menuitem', { name: /Always allow python3 commands/ });
    await expect(always).toBeVisible();
    await always.tap();

    const resolved = await promptResponse;
    promptResponse = undefined;
    expect(resolved.status()).toBe(200);
    expect((await resolved.json()).allowed).toBe(true);

    await expect.poll(
      () => psql(`SELECT payload->>'persist_scope' FROM events WHERE aggregate_id = '${threadId}' AND event_type = 'CodingAgentPermissionResolved'`),
      { intervals: [400], timeout: 10_000 },
    ).toBe('narrow');
    const after = await apiContext.get('/api/v1/cc-allowed-tools');
    expect(after.status()).toBe(200);
    expect((await after.json()).contents as string).toContain('Bash(python3:*)');
  } finally {
    const parked = promptResponse?.catch(() => undefined);
    await apiContext.put('/api/v1/cc-allowed-tools', { data: { contents: snapshot } }).catch(() => undefined);
    await apiContext.dispose();
    await parked;
    await setDevicePreference(page, 'ui-scale', '100').catch(() => undefined);
    psql([
      `DELETE FROM events WHERE aggregate_id = '${threadId}'`,
      `DELETE FROM thread_summaries WHERE thread_id = '${threadId}'`,
    ].join(';\n'));
  }
});
