import { randomUUID } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect } from '@playwright/test';
import { psql, seedThreadRow, WORKSPACE } from './db-helpers';
import { getBaseUrl } from './address';
import { waitForEventStream } from './helpers';

const REPORTS = '/~/api/v1/diagnostic-bundles';
const AUTH = '/~/api/v1/auth';
const MAINTAINER_CONSENT = 'Send encrypted diagnostics to the Lucidos maintainer, without conversation text.';

function seedFailedReply() {
  const id = randomUUID();
  const event = randomUUID();
  const now = new Date().toISOString();
  const title = 'Diagnostic reply fixture';
  psql(`${seedThreadRow({ id, title, now, status: 'failed', archiveState: 'inbox' })};
    INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES
      ('${randomUUID()}', 'MessageReceived', '{"text":"Check the test fixture","channel":"chat","mode":"human"}', '${now}', 'thread', '${id}', '${id}'),
      ('${event}', 'ResponseFailed', '{"error":"Test response failed"}', '${now}', 'thread', '${id}', '${id}');
    INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id) VALUES
      ('${randomUUID()}', 'InternalFaultRecorded', '{"type":"InternalFaultRecorded","data":{"kind":"panic"}}', '${now}', 'system', 'diagnostic');`);
  return { id, title, event };
}

test('the owner diagnostic journeys require ADR 0883 approval and load real destinations', async ({ page, request }) => {
  test.skip(process.env.LUCIDOS_E2E_GATEWAY !== 'own', 'requires the disposable e2e gateway');
  const { LUCIDOS_GATEWAY_PORT: port, LUCIDOS_WORKSPACE_ID: slug, LUCIDOS_PRIVATE_DIR: privateDir } = process.env;
  if (!port || !slug || !privateDir) throw new Error('The disposable gateway did not publish its identity');
  const origin = `https://127.0.0.1:${port}`;
  const workspace = `${origin}/${slug}/`;
  const local = { 'x-lucidos-local-token': readFileSync(join(privateDir, 'local-token'), 'utf8').trim() };
  const label = `Diagnostic e2e ${randomUUID()}`;
  const mint = await request.post(origin + AUTH + '/pairing-code', { headers: local });
  expect(mint.status()).toBe(200);
  const { secret } = await mint.json();
  const context = seedFailedReply();

  try {
    await page.goto(origin + '/~/');
    const paired = await page.evaluate(async ({ auth, code, label }) => (await fetch(`${auth}/pair`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ code, label }),
    })).status, { auth: AUTH, code: secret, label });
    expect(paired).toBe(200);

    await page.goto(workspace);
    await waitForEventStream(page);
    const settings = await page.evaluate(async path => (await fetch(path, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ target: 'settings', params: { settings_view: 'debugging' } }),
    })).status, `/${slug}/api/v1/ui/navigate`);
    expect(settings).toBeLessThan(300);
    const count = page.getByText(/problems? since your last report/);
    const open = page.getByRole('button', { name: 'Send diagnostics', exact: true });
    await expect(count).toBeVisible();
    await open.click();
    const settingsDialog = page.getByRole('dialog', { name: 'Send diagnostics' });
    await expect(settingsDialog.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
    await expect(settingsDialog.getByRole('button', { name: 'Save to file' })).toBeEnabled();
    await expect(settingsDialog.getByText(MAINTAINER_CONSENT, { exact: false })).toBeVisible();
    await settingsDialog.locator('.dropdown-trigger').click();
    const ownWorkspace = page.locator('.dropdown-option:visible').filter({ hasNotText: 'Lucidos maintainer' }).first();
    const ownWorkspaceLabel = (await ownWorkspace.locator('.dropdown-option-label').innerText()).trim();
    await ownWorkspace.click();
    await expect(settingsDialog.getByText(`Send diagnostics to ${slug}, keeping conversation text.`, { exact: false })).toBeVisible();
    await settingsDialog.getByRole('button', { name: 'Cancel' }).click();

    // INVARIANT: A pre-upgrade same-origin document with only the paired cookie and
    // a valid Referer cannot invoke diagnostic send or download without an ADR 0883 signature.
    for (const action of ['send', 'download'] as const) {
      const unsigned = await page.evaluate(async ({ url, source }) => {
        const res = await fetch(url, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            source,
            destination: { kind: 'workspace', workspace: source },
            context: null,
            note: null,
          }),
        });
        return { status: res.status, body: await res.json().catch(() => null) };
      }, { url: `${REPORTS}/${action}`, source: slug });
      expect(unsigned.status).toBe(403);
      expect(unsigned.body).toMatchObject({ reason: 'approval_attestation_required', changed: false });
    }

    const splash = await page.context().newPage();
    try {
      const assets = (path: string) => readFileSync(new URL(`../../lucidos-gateway/src/${path}`, import.meta.url), 'utf8');
      const splashUrl = origin + '/diagnostic-splash-fixture';
      await splash.route(splashUrl, route => route.fulfill({ status: 503, contentType: 'text/html', body: `<!doctype html>
        <a data-diagnostic-source="${slug}" href="#send-diagnostics">Send diagnostics</a>
        ${assets('diagnostic_splash.html')}
        <script>${assets('diagnostic_splash.js')}</script>` }));
      await splash.goto(splashUrl);
      await splash.getByRole('link', { name: 'Send diagnostics' }).click();
      const dialog = splash.getByRole('dialog');
      await expect(dialog.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
      await expect(dialog.getByRole('button', { name: 'Save to file' })).toBeEnabled();
      await expect(dialog.getByText(MAINTAINER_CONSENT, { exact: false })).toBeVisible();
      await dialog.getByLabel('Send to').selectOption({ label: ownWorkspaceLabel });
      await expect(dialog.getByText(`Send diagnostics to ${slug}, keeping conversation text.`, { exact: false })).toBeVisible();
    } finally {
      await splash.close();
    }

    // INVARIANT: Enabled UI uses browser-local fixtures and never sends a real report.
    await page.route(`**${REPORTS}/options?*`, route => route.fulfill({ json: {
      destinations: [{ destination: { kind: 'maintainer' }, label: 'Lucidos maintainer',
        consent: MAINTAINER_CONSENT, unavailable: null }],
      unreachable_gateways: [], note_max_chars: 4000, note_consent: 'Your note is sent as you wrote it.',
    } }));
    let refusal: { status: number; body: Record<string, unknown> } | null = {
      status: 502,
      body: { error: 'The receiving workspace is not running', changed: false },
    };
    let submitted: unknown;
    await page.route(`**${REPORTS}/send`, async route => {
      submitted = route.request().postDataJSON();
      if (refusal) {
        return route.fulfill({ status: refusal.status, json: refusal.body });
      }
      const id = randomUUID();
      const dir = join(WORKSPACE, '.lucidos', 'sent-diagnostic-reports');
      mkdirSync(dir, { recursive: true, mode: 0o700 });
      writeFileSync(join(dir, id), JSON.stringify({
        id, destination: 'maintainer', report_code: 'K7QM-4X2P', size_bytes: 300, sources: ['events'], device_id: null,
      }), { mode: 0o600 });
      const receipt = await request.post(`${getBaseUrl()}/api/v1/diagnostic-bundles/sent`, { headers: local });
      if (!receipt.ok()) throw new Error(`The test receipt was not recorded (HTTP ${receipt.status()})`);
      return route.fulfill({ json: { destination: 'maintainer', report_code: 'K7QM-4X2P', recording: 'recorded' } });
    });
    await open.click();
    const note = 'The test reply stopped';
    await settingsDialog.getByRole('textbox', { name: /What went wrong/ }).fill(note);
    await expect(settingsDialog.getByText('Your note is sent as you wrote it.', { exact: false })).toBeVisible();
    const send = settingsDialog.getByRole('button', { name: 'Send', exact: true });
    await send.click();
    await expect(settingsDialog.getByRole('alert')).toHaveText('The receiving workspace is not running');
    await expect(send).toBeEnabled();
    await expect(settingsDialog.getByRole('button', { name: 'Save to file' })).toBeEnabled();
    await expect(count).toBeVisible();
    refusal = null;
    await send.click();
    await expect(settingsDialog.getByText('Sent. Report code K7QM-4X2P')).toBeVisible();
    expect(submitted).toEqual({ source: slug, destination: { kind: 'maintainer' }, context: null, note });
    await settingsDialog.getByRole('button', { name: 'Done' }).click();
    await expect(count).toHaveCount(0);

    await page.goto(`${workspace}#thread=${context.id}`);
    const report = page.getByRole('dialog', { name: 'Report this problem' });
    await page.locator('.thread-title-menu:visible').first().click();
    await page.getByRole('menuitem', { name: 'Report a problem…' }).click();
    await expect(report.getByText(`About: ${context.title}`, { exact: false })).toBeVisible();
    await report.getByRole('button', { name: 'Cancel' }).click();
    await page.getByRole('button', { name: 'Report problem', exact: true }).click();
    await expect(report.getByText(`About: Failed reply in ${context.title}`, { exact: false })).toBeVisible();
    await report.getByRole('button', { name: 'Send', exact: true }).click();
    await expect(report.getByText('Sent. Report code K7QM-4X2P')).toBeVisible();
    expect(submitted).toMatchObject({ context: { thread_id: context.id, failed_event_id: context.event } });
    await report.getByRole('button', { name: 'Done' }).click();
    refusal = { status: 502, body: { error: 'The receiving workspace did not answer' } };
    await page.getByRole('button', { name: 'Report problem', exact: true }).click();
    const resend = report.getByRole('button', { name: 'Send', exact: true });
    await resend.click();
    await expect(report.getByRole('alert')).toContainText('Check the recipient');
    await expect(resend).toBeDisabled();
    await expect(report.getByRole('button', { name: 'Save to file' })).toBeEnabled();
  } finally {
    const listed = await request.get(origin + AUTH + '/devices', { headers: local });
    expect(listed.status()).toBe(200);
    const device = ((await listed.json()) as Array<{ id: string; label: string }>).find(d => d.label === label);
    if (device) {
      const revoked = await request.delete(`${origin}${AUTH}/devices/${device.id}`, { headers: local });
      expect(revoked.status()).toBe(204);
    }
  }
});
