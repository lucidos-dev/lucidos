import { randomUUID } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, type Locator } from '@playwright/test';
import { psql, seedThreadRow, WORKSPACE } from './db-helpers';
import { getBaseUrl } from './address';
import { waitForEventStream } from './helpers';

const REPORTS = '/~/api/v1/diagnostic-bundles';
const AUTH = '/~/api/v1/auth';
const MAINTAINER_CONSENT = 'Send encrypted diagnostics to the Lucidos maintainer, without conversation text.';
const NDJSON = 'application/x-ndjson';

test.use({ colorScheme: 'dark', deviceScaleFactor: 4 });

async function buttonInkOffset(button: Locator) {
  const ink = await button.screenshot();
  const blank = await button.screenshot({ style: '.diagnostic-dialog .action-btn { color: transparent !important; }' });
  return button.evaluate(async (_, [ink, blank]) => {
    const readPixels = async (base64: string) => {
      const image = new Image();
      image.src = `data:image/png;base64,${base64}`;
      await image.decode();
      const canvas = document.createElement('canvas');
      canvas.width = image.width;
      canvas.height = image.height;
      const context = canvas.getContext('2d')!;
      context.drawImage(image, 0, 0);
      return context.getImageData(0, 0, image.width, image.height);
    };
    const foreground = await readPixels(ink);
    const background = await readPixels(blank);
    let top = foreground.height;
    let bottom = -1;
    for (let index = 0; index < foreground.data.length; index += 4) {
      if ([0, 1, 2].some(c => Math.abs(foreground.data[index + c] - background.data[index + c]) > 32)) {
        const row = Math.floor(index / (4 * foreground.width));
        top = Math.min(top, row);
        bottom = Math.max(bottom, row);
      }
    }
    if (bottom < top) throw new Error('Button label did not paint any visible ink');
    return ((top + bottom + 1) / 2 - foreground.height / 2) / window.devicePixelRatio;
  }, [ink.toString('base64'), blank.toString('base64')]);
}

async function expectDialogGeometry(report: Locator) {
  const page = report.page();
  const workerError = page.locator('.toast-error').filter({ hasText: 'Service worker registration failed.' });
  if (await workerError.isVisible()) {
    await workerError.getByRole('button', { name: 'Dismiss' }).click();
    await expect(workerError).not.toBeVisible();
  }
  const note = report.getByRole('textbox', { name: 'What went wrong? (optional)' });
  const viewport = page.viewportSize()!;
  const original = await page.evaluate(() => {
    const { style } = document.documentElement;
    const old = ['--user-ui-scale', '--font-ui'].map(key => [key, style.getPropertyValue(key)]);
    style.setProperty('--user-ui-scale', '175%');
    style.setProperty('--font-ui', "'Commit Mono', monospace");
    return old;
  });
  try {
    await expect(page.locator('html')).toHaveAttribute('data-theme-mode', 'dark');
    await note.focus();
    for (const size of [viewport, { width: 390, height: 844 }]) {
      await page.setViewportSize(size);
      const geometry = await note.evaluate((textarea: HTMLTextAreaElement) => {
        const dialog = textarea.closest<HTMLElement>('.diagnostic-dialog')!;
        const probe = document.createElement('span');
        probe.style.cssText = 'position: absolute; width: var(--focus-ring-width);';
        dialog.append(probe);
        const ring = probe.getBoundingClientRect().width;
        probe.remove();
        return {
          ring,
          gap: textarea.getBoundingClientRect().top - textarea.labels![0].getBoundingClientRect().bottom,
          textareaRadius: getComputedStyle(textarea).borderTopLeftRadius,
          dropdownRadius: getComputedStyle(dialog.querySelector('.dropdown-trigger')!).borderTopLeftRadius,
          overflow: dialog.scrollWidth - dialog.clientWidth,
        };
      });
      expect(geometry.ring).toBeGreaterThan(0);
      expect(geometry.gap).toBeGreaterThan(geometry.ring);
      expect(geometry.textareaRadius).toBe(geometry.dropdownRadius);
      expect(geometry.overflow).toBeLessThanOrEqual(1);
    }
    await page.setViewportSize(viewport);
    for (const name of ['Send', 'Save to file']) {
      const button = report.getByRole('button', { name, exact: true });
      const loaded = await button.evaluate(async element => {
        const { fontWeight, fontSize, fontFamily } = getComputedStyle(element);
        const faces = await document.fonts.load(`${fontWeight} ${fontSize} ${fontFamily}`, element.textContent!);
        return faces.some(face => face.family.replace(/['"]/g, '') === 'Commit Mono' && face.status === 'loaded');
      });
      expect(loaded).toBe(true);
      expect(Math.abs(await buttonInkOffset(button)), `${name} ink offset in CSS pixels`).toBeLessThanOrEqual(1.5);
    }
  } finally {
    await page.setViewportSize(viewport);
    await page.evaluate(original => {
      for (const [key, value] of original) document.documentElement.style.setProperty(key, value);
    }, original);
  }
}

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
    let finishSend: () => void;
    const readyToFinish = new Promise<void>(resolve => { finishSend = resolve; });
    await page.route(`**${REPORTS}/send`, async route => {
      expect(route.request().headers().accept).toBe(NDJSON);
      submitted = route.request().postDataJSON();
      if (refusal) {
        return route.fulfill({ status: refusal.status, json: refusal.body });
      }
      await readyToFinish;
      const id = randomUUID();
      const dir = join(WORKSPACE, '.lucidos', 'sent-diagnostic-reports');
      mkdirSync(dir, { recursive: true, mode: 0o700 });
      writeFileSync(join(dir, id), JSON.stringify({
        id, destination: 'maintainer', report_code: 'K7QM-4X2P', size_bytes: 300, sources: ['events'], device_id: null,
      }), { mode: 0o600 });
      const receipt = await request.post(`${getBaseUrl()}/api/v1/diagnostic-bundles/sent`, { headers: local });
      if (!receipt.ok()) throw new Error(`The test receipt was not recorded (HTTP ${receipt.status()})`);
      const result = { destination: 'maintainer', report_code: 'K7QM-4X2P', recording: 'recorded' };
      if (route.request().postDataJSON().context) return route.fulfill({ json: result });
      const frames = [{ type: 'stage', stage: 'collecting' }, { type: 'done', result }];
      return route.fulfill({ contentType: NDJSON, body: frames.map(frame => JSON.stringify(frame) + '\n').join('') });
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
    try {
      await send.click();
      const progress = page.getByRole('dialog', { name: 'Sending diagnostics' });
      await expect(progress.getByRole('progressbar')).toBeVisible();
      await expect(progress.getByText(/^[1-9]\d*s$/)).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(progress).toBeVisible();
    } finally {
      finishSend!();
    }
    await expect(settingsDialog.getByText('Sent. Report code K7QM-4X2P')).toBeVisible();
    expect(submitted).toEqual({ source: slug, destination: { kind: 'maintainer' }, context: null, note });
    await settingsDialog.getByRole('button', { name: 'Done' }).click();
    await expect(count).toHaveCount(0);

    await page.goto(`${workspace}#thread=${context.id}`);
    const report = page.getByRole('dialog', { name: 'Report this problem' });
    await page.locator('.thread-title-menu:visible').first().click();
    await page.getByRole('menuitem', { name: 'Report a problem…' }).click();
    const about = report.locator('.diagnostic-about-card');
    await expect(about.getByText('About', { exact: true })).toBeVisible();
    await expect(about.getByText(context.title, { exact: true })).toBeVisible();
    await expectDialogGeometry(report);
    await report.getByRole('button', { name: 'Cancel' }).click();
    await page.getByRole('button', { name: 'Report problem', exact: true }).click();
    await expect(about.getByText(`Failed reply in ${context.title}`, { exact: true })).toBeVisible();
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
