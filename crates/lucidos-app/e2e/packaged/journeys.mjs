import { chromium, webkit } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { createHash, X509Certificate } from 'node:crypto';
import { copyFileSync, readdirSync, readFileSync, rmSync, statSync, truncateSync } from 'node:fs';
import { mkdir, mkdtemp, writeFile } from 'node:fs/promises';
import { connect } from 'node:tls';
import { join, relative, resolve } from 'node:path';
import { startFakeModel, FAKE_MODEL_ID } from './fake-model.mjs';
import { DisposableService, freePort } from './service.mjs';
import { checkUsableUi, openContext, refusedResponses } from './usable-ui.mjs';

const WRITE = 'write_file';
const READ = 'read_file';
const BASH = 'run_bash';
const PLAN_NAME = 'training-plan.md';
const PLAN_PATH = `artifacts/${PLAN_NAME}`;
const PLAN_TEXT = '# Weekly training plan\n\n- Monday: 30 minutes easy run\n- Wednesday: strength, 45 minutes\n- Saturday: long walk\n';
const ASK = 'ask_user_question';
const INTERVIEW_QUESTION = 'What would you like help with first?';
const INTERVIEW_PICK = 'Weekly training plan';
const SAVED_REPLY = 'Your weekly training plan is saved.';
const PUBLISH_REQUEST = 'Publish the plan to the remote.';
const PUBLISHED_REPLY = 'The push command has finished.';
const FOLLOW_UP = 'What is in my training plan?';
const QUOTED_PREFIX = 'Your plan says:';
const MODEL_LABEL = 'Fake local model';
const DESKTOP_LABEL = 'Test MacBook';
const PHONE_LABEL = 'Test iPhone';
const STRANGER_LABEL = 'Test laptop';
const RESTORED_NAME = 'Restored journeys';
const LONG = 240_000;
const SHORT = 30_000;

const SCRIPT = [
  {
    label: 'interview-question',
    when: { lastUser: 'interview me about my work', toolOffered: ASK },
    reply: {
      toolCalls: [{
        name: ASK,
        arguments: {
          message: 'Let us set up your workspace.',
          questions: [{ question: INTERVIEW_QUESTION, options: [{ label: INTERVIEW_PICK }, { label: 'Tidy my notes' }] }],
        },
      }],
    },
  },
  {
    label: 'save-plan',
    when: { afterTool: ASK, toolOffered: WRITE },
    reply: request => (request.toolResult.content.includes(INTERVIEW_PICK)
      ? { toolCalls: [{ name: WRITE, arguments: { path: PLAN_PATH, content: PLAN_TEXT } }] }
      : { text: `The card answer did not name ${INTERVIEW_PICK}: ${request.toolResult.content}` }),
  },
  { label: 'confirm-save', when: { afterTool: WRITE }, reply: { text: SAVED_REPLY } },
  {
    label: 'publish',
    when: { lastUser: 'publish the plan', toolOffered: BASH },
    reply: { toolCalls: [{ name: BASH, arguments: { command: 'git push', description: 'Publish the training plan' } }] },
  },
  { label: 'after-publish', when: { afterTool: BASH }, reply: { text: PUBLISHED_REPLY } },
  {
    label: 'read-plan',
    when: { lastUser: 'what is in my training plan', toolOffered: READ },
    reply: { toolCalls: [{ name: READ, arguments: { path: PLAN_PATH } }] },
  },
  {
    label: 'quote-plan',
    when: { afterTool: READ },
    reply: request => ({ text: `${QUOTED_PREFIX} ${request.toolResult.content.includes('Saturday: long walk') ? 'Saturday: long walk' : 'nothing I could read'}` }),
  },
];

const args = Object.fromEntries(process.argv.slice(2).map(arg => arg.replace(/^--/, '').split(/=(.*)/s).slice(0, 2)));
if (!args.app || !args.out || !args.sealer) {
  throw new Error('usage: journeys.mjs --app=<bundle executable> --sealer=<seal_fixture binary> --out=<dir>');
}
const APP_BUNDLE = resolve(args.app, '../../..');
await mkdir(args.out, { recursive: true });
const parent = await mkdtemp('/tmp/lucidos-jny.');
const service = new DisposableService({
  appBin: args.app, scope: join(parent, 'run'), port: await freePort(), log: join(args.out, 'service.log'),
});
const origin = `https://localhost:${service.port}`;
const report = {
  app: args.app, scope: service.scope, origin, startedAt: new Date().toISOString(),
  steps: [], timings: {}, offOrigin: [], refused: [], enginePeers: [], productRequests: {}, ok: false,
};
const browsers = [];
const pages = {};
const traffics = {};
let fake = null;
let slug = null;
let restoredSlug = null;

function loopbackPeer(address) {
  return /^(127\.|\[?::1\]?|localhost|\*)/.test(address);
}

function sampleEnginePeers() {
  const pids = Object.keys(service.owned().processes);
  if (pids.length === 0) return;
  let out = '';
  try {
    out = execFileSync('lsof', ['-nP', '-a', '-p', pids.join(','), '-i'], { encoding: 'utf8' });
  } catch (error) {
    out = error.stdout ?? '';
  }
  for (const line of out.split('\n')) {
    const peer = line.match(/->(\S+)/)?.[1];
    if (!peer) continue;
    const host = peer.replace(/:\d+$/, '');
    if (!loopbackPeer(host) && !report.enginePeers.includes(peer)) report.enginePeers.push(peer);
  }
}

async function shootAll(tag) {
  for (const [name, page] of Object.entries(pages)) {
    if (page.isClosed()) continue;
    const base = join(args.out, `${tag}-${name}`);
    await page.screenshot({ path: `${base}.png`, fullPage: false }).catch(() => {});
    await writeFile(`${base}.html`, await page.content().catch(() => '')).catch(() => {});
  }
}

async function step(journey, name, kind, fn) {
  const entry = { journey, name, kind, ok: false };
  report.steps.push(entry);
  const started = Date.now();
  try {
    const evidence = await fn();
    if (evidence !== undefined) entry.evidence = evidence;
    entry.ok = true;
  } catch (error) {
    entry.error = error.message;
    await shootAll(`fail-${journey}-${name}`);
    throw error;
  } finally {
    entry.ms = Date.now() - started;
    const label = `${entry.ok ? 'PASS' : 'FAIL'} [${journey}] ${name} (${kind}, ${entry.ms} ms)`;
    console.log(label);
  }
}

async function spkiHashes() {
  const ca = readFileSync(join(service.scope, 'loopback-ca.pem'));
  const leaf = await new Promise((done, reject) => {
    const socket = connect({ host: '127.0.0.1', port: service.port, servername: 'localhost', ca }, () => {
      const cert = socket.getPeerX509Certificate();
      socket.end();
      done(cert);
    });
    socket.once('error', reject);
  });
  return [new X509Certificate(ca), leaf].map(cert =>
    createHash('sha256').update(cert.publicKey.export({ type: 'spki', format: 'der' })).digest('base64'));
}

async function newPage(browser, name, project, overrides = {}) {
  const { context, traffic } = await openContext(browser, project, origin, overrides);
  const page = await context.newPage();
  page.setDefaultTimeout(SHORT);
  pages[name] = page;
  traffics[name] = traffic;
  return page;
}

async function mintPairingCode(label) {
  const query = new URLSearchParams({ label, origin });
  const minted = await service.fetch(`/~/api/v1/auth/pairing-code?${query}`, { method: 'POST', body: {} });
  if (minted.status !== 200 || !minted.json?.secret) throw new Error(`pairing-code answered ${minted.status}: ${minted.text.slice(0, 200)}`);
  return minted.json.pair_url ?? minted.json.secret;
}

async function sessionOf(page) {
  const response = await page.context().request.get(`${origin}/~/api/v1/auth/session`, { failOnStatusCode: false });
  return response.ok() ? response.json() : { paired: false, status: response.status() };
}

async function submitPairing(page, label) {
  await page.getByLabel('Pairing secret or link').fill(await mintPairingCode(label));
  await page.getByLabel('Name this device (optional)').fill(label);
  await page.getByRole('button', { name: 'Pair', exact: true }).click();
}

async function openSettings(page, section) {
  const settingsItem = page.locator('.drawer-item', { hasText: 'Settings' });
  if (!(await settingsItem.isVisible())) await page.locator('button.hamburger-panel:visible').first().click();
  await settingsItem.click();
  await page.getByText(section, { exact: true }).locator('visible=true').first().click();
}

async function sendPrompt(page, text) {
  const input = page.locator('textarea[data-role="prompt-input"]:visible').first();
  await input.fill(text);
  await page.locator('button.send-cancel-morph[aria-label="Send message"]:visible').first().click();
}

async function waitForText(page, text, timeout = LONG) {
  await page.getByText(text).locator('visible=true').first().waitFor({ timeout });
}

const workspacePaths = new Map();

function workspaceDir(id) {
  const path = workspacePaths.get(id);
  if (!path) throw new Error(`workspace ${id} is not in the gateway's workspace list`);
  return path;
}

function findFile(root, name) {
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    if (entry.name === '.git' || entry.name === '.lucidos') continue;
    const path = join(root, entry.name);
    if (entry.isDirectory()) {
      const found = findFile(path, name);
      if (found) return found;
    } else if (entry.name === name) {
      return path;
    }
  }
  return null;
}

function hashTree(root) {
  const manifest = {};
  const walk = dir => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === '.git' || entry.name === '.lucidos') continue;
      const path = join(dir, entry.name);
      if (entry.isDirectory()) walk(path);
      else if (entry.isFile()) manifest[relative(root, path)] = createHash('sha256').update(readFileSync(path)).digest('hex');
    }
  };
  walk(root);
  return manifest;
}

async function threadIds(id) {
  const listed = await service.fetch(`/${id}/api/v1/threads/list`);
  if (listed.status !== 200) throw new Error(`threads/list on ${id} answered ${listed.status}`);
  const rows = Array.isArray(listed.json) ? listed.json : listed.json?.threads ?? listed.json?.items ?? [];
  return rows.map(row => row.id ?? row.thread_id).filter(Boolean).sort();
}

async function workspaceList() {
  const listed = await service.fetch('/~/api/v1/control/workspaces');
  if (listed.status !== 200) throw new Error(`workspace list answered ${listed.status}`);
  for (const w of listed.json.workspaces) workspacePaths.set(w.id, w.path);
  return listed.json.workspaces.map(w => ({ id: w.id, name: w.name })).sort((a, b) => a.id.localeCompare(b.id));
}

async function waitEngineHealthy(id) {
  const deadline = Date.now() + LONG;
  while (Date.now() < deadline) {
    const health = await service.fetch(`/${id}/api/v1/health`).catch(() => null);
    if (health?.status === 200) return;
    await new Promise(done => setTimeout(done, 1000));
  }
  throw new Error(`workspace ${id} engine never became healthy`);
}

function seal(output) {
  const env = {
    PATH: '/usr/bin:/bin:/usr/sbin:/sbin',
    HOME: join(service.scope, 'home'),
    LUCIDOS_SECRET_KEY_STORE: 'file',
    LUCIDOS_PRIVATE_DIR: join(service.scope, 'private'),
    LUCIDOS_PG_BIN_DIR: join(APP_BUNDLE, 'Contents/Resources/postgres/bin'),
    LUCIDOS_PG_LIB_DIR: join(APP_BUNDLE, 'Contents/Resources/postgres/lib'),
  };
  const stdout = execFileSync(args.sealer, [
    '--scope', service.scope, '--workspace-id', slug, '--workspace', workspaceDir(slug), '--output', output,
  ], { env, encoding: 'utf8' });
  return JSON.parse(stdout.trim().split('\n').at(-1));
}

async function expectRequest(name, trafficName, method, pattern) {
  const deadline = Date.now() + SHORT;
  while (Date.now() < deadline) {
    const hit = traffics[trafficName].responses.find(r => r.method === method && pattern.test(`${r.path}${r.query}`) && r.status < 400);
    if (hit) {
      report.productRequests[name] = { page: trafficName, ...hit };
      return;
    }
    await new Promise(done => setTimeout(done, 250));
  }
  throw new Error(`no successful UI-issued ${method} ${pattern} from ${trafficName}`);
}

async function waitRestoreIdle(page) {
  const deadline = Date.now() + LONG;
  for (;;) {
    const status = await (await page.context().request.get(`${origin}/~/api/v1/control/restore-status`)).json();
    if (status.status === 'idle') return;
    if (Date.now() > deadline) throw new Error(`an earlier restore result stayed ${status.status}`);
    await dismissRestoreBanner(page);
    await page.waitForTimeout(250);
  }
}

async function restoreThroughPicker(page, archive, key, name) {
  await page.goto(`${origin}/~/?pick`);
  await waitRestoreIdle(page);
  await page.getByRole('button', { name: 'Restore from backup' }).click();
  await page.locator('.ws-picker-restore-drop input[type=file]').setInputFiles(archive);
  await page.getByPlaceholder('Paste the key you saved').fill(key);
  await page.getByPlaceholder('Name for the restored workspace').fill(name);
  await page.getByRole('button', { name: 'Restore', exact: true }).click();
  const banner = page.locator('.ws-picker-restore-banner[data-state="completed"], .ws-picker-restore-banner[data-state="failed"]');
  await banner.first().waitFor({ timeout: LONG });
  return { state: await banner.first().getAttribute('data-state'), text: (await banner.first().innerText()).trim() };
}

async function dismissRestoreBanner(page) {
  const dismiss = page.locator('.ws-picker-restore-banner').getByRole('button', { name: 'Dismiss' });
  if (await dismiss.isVisible().catch(() => false)) await dismiss.click();
}

async function journeys() {
  report.timings.healthyMs = await service.waitHealthy();
  const spki = await spkiHashes();
  const chrome = await chromium.launch({ headless: true, args: [`--ignore-certificate-errors-spki-list=${spki.join(',')}`] });
  const safari = await webkit.launch({ headless: true });
  browsers.push(chrome, safari);
  const sampler = setInterval(() => {
    try {
      sampleEnginePeers();
    } catch (error) {
      report.samplerErrors = [...(report.samplerErrors ?? []), error.message].slice(-5);
    }
  }, 5000);
  try {
    const desktop = await newPage(chrome, 'desktop', 'desktop-chromium');
    const cdp = await desktop.context().newCDPSession(desktop);
    await cdp.send('WebAuthn.enable');
    await cdp.send('WebAuthn.addVirtualAuthenticator', {
      options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
    });
    await desktop.addLocatorHandler(desktop.getByText('Choose how this workspace remembers'), async () => {
      await desktop.getByRole('button', { name: 'Use Classic' }).click();
      report.memoryChoice = 'Classic';
    });
    await desktop.addLocatorHandler(desktop.getByRole('dialog', { name: 'Confirm approval session' }), async dialog => {
      await dialog.locator('[data-role="approval-webauthn-continue"]').click();
      await dialog.waitFor({ state: 'hidden' });
    });

    await step('1-access-desktop', 'picker renders with every asset', 'real', async () => {
      const usable = await checkUsableUi(desktop, { origin, expect: 'pair-desktop' });
      if (!usable.ok) throw new Error(usable.failures.join('; '));
      return { documentMs: usable.documentMs, readyMs: usable.readyMs, referenced: usable.referenced };
    });
    await step('1-access-desktop', 'pair with a pasted secret link', 'real', async () => {
      await submitPairing(desktop, DESKTOP_LABEL);
      await desktop.getByRole('button', { name: '+ New workspace' }).waitFor();
      if (!(await sessionOf(desktop)).paired) throw new Error('desktop session is not paired');
      await expectRequest('pair-desktop', 'desktop', 'POST', /^\/~\/api\/v1\/auth\/pair$/);
    });

    const phone = await newPage(chrome, 'phone', 'phone-chromium');
    await step('2-access-phone', 'phone renders Install Lucidos first with every asset', 'real', async () => {
      const usable = await checkUsableUi(phone, { origin, expect: 'pair-phone' });
      if (!usable.ok) throw new Error(usable.failures.join('; '));
      await phone.getByRole('button', { name: 'Pair this browser instead' }).click();
      await phone.getByLabel('Pairing secret or link').waitFor();
      return { documentMs: usable.documentMs, readyMs: usable.readyMs, referenced: usable.referenced };
    });
    const phoneSafari = await newPage(safari, 'phone-webkit', 'phone-webkit');
    await step('2-access-phone', 'WebKit iPhone renders Install Lucidos first', 'real', async () => {
      const usable = await checkUsableUi(phoneSafari, { origin, expect: 'pair-phone' });
      if (!usable.ok) throw new Error(usable.failures.join('; '));
      return { documentMs: usable.documentMs, readyMs: usable.readyMs, referenced: usable.referenced };
    });

    await step('3-first-use', 'create a workspace from the picker', 'real', async () => {
      const name = desktop.getByPlaceholder('Workspace name');
      if (!(await name.isVisible())) await desktop.getByRole('button', { name: '+ New workspace' }).click();
      await name.fill('Journeys');
      await desktop.getByRole('button', { name: 'Create', exact: true }).click();
      await desktop.waitForURL(url => !url.pathname.startsWith('/~/'), { timeout: LONG });
      slug = new URL(desktop.url()).pathname.split('/')[1];
      await desktop.getByRole('heading', { name: 'Welcome to Lucidos' }).waitFor({ timeout: LONG });
      await expectRequest('create-workspace', 'desktop', 'POST', /^\/~\/api\/v1\/control\/workspaces$/);
      await workspaceList();
      return { slug, path: workspaceDir(slug) };
    });
    fake = await startFakeModel({ script: SCRIPT });
    await step('3-first-use', 'point Local (OpenAI-compatible) at the loopback fake', 'real', async () => {
      await desktop.getByRole('button', { name: 'Set up your AI provider' }).click();
      const toggle = desktop.getByLabel('Enable Local (OpenAI-compatible)');
      await toggle.waitFor();
      await toggle.check({ force: true });
      const baseUrl = desktop.getByPlaceholder('http://localhost:11434/v1');
      const save = desktop.getByRole('button', { name: 'Save base URL' });
      for (let attempt = 0; attempt < 5 && !(await save.isEnabled()); attempt += 1) {
        await baseUrl.fill(fake.baseUrl);
        await desktop.waitForTimeout(500);
      }
      await save.click();
      await expectRequest('provider-setup', 'desktop', 'PUT', new RegExp(`^/${slug}/api/v1/preferences\\?key=local_base_url`));
      return { baseUrl: fake.baseUrl };
    });
    await step('3-first-use', 'add the model in Manage models and pick it for chat', 'real', async () => {
      await openSettings(desktop, 'Models');
      await desktop.getByText('Add Model', { exact: true }).click();
      await desktop.getByPlaceholder('claude-fable-5').fill(FAKE_MODEL_ID);
      await desktop.getByPlaceholder('Fable 5').fill(MODEL_LABEL);
      const provider = desktop.locator('.settings-row', { has: desktop.locator('.settings-row-label', { hasText: /^Provider$/ }) })
        .locator('.dropdown-trigger');
      if (!(await provider.innerText()).includes('Local (OpenAI-compatible)')) {
        await provider.click();
        await desktop.getByRole('option', { name: /Local \(OpenAI-compatible\)/ }).first().click();
      }
      await desktop.getByRole('button', { name: 'Add', exact: true }).click();
      await expectRequest('add-model', 'desktop', 'POST', new RegExp(`^/${slug}/api/v1/models$`));
      const chatModel = desktop.locator('.settings-row[data-search-anchor="models:chat-model"] .model-selection-value');
      const picked = await chatModel.filter({ hasText: MODEL_LABEL }).waitFor({ timeout: 10_000 }).then(() => true, () => false);
      if (!picked) {
        await chatModel.click();
        await desktop.locator('[role="listbox"]').getByText(MODEL_LABEL).first().click();
        await expectRequest('pick-chat-model', 'desktop', 'PUT', new RegExp(`^/${slug}/api/v1/preferences\\?key=chat_model`));
      }
      await chatModel.filter({ hasText: MODEL_LABEL }).waitFor();
      return { chatModel: await chatModel.innerText(), selectedAutomatically: picked };
    });
    await step('3-first-use', 'setup interview card answer saves an artifact through write_file', 'simulated', async () => {
      await desktop.goto(`${origin}/${slug}/`);
      await desktop.getByRole('button', { name: 'Help me get the most out of Lucidos' }).click();
      await waitForText(desktop, INTERVIEW_QUESTION);
      await desktop.getByRole('button', { name: `Answer: ${INTERVIEW_PICK}` }).locator('visible=true').first().click();
      await waitForText(desktop, SAVED_REPLY);
      const saved = findFile(workspaceDir(slug), PLAN_NAME);
      if (!saved || readFileSync(saved, 'utf8') !== PLAN_TEXT) throw new Error(`artifact ${PLAN_NAME} missing or different under ${workspaceDir(slug)}`);
      await expectRequest('interview', 'desktop', 'POST', new RegExp(`^/${slug}/api/v1/chat/stream$`));
      return { artifact: relative(workspaceDir(slug), saved), toolsOffered: fake.requests.find(r => r.toolNames.length)?.toolNames };
    });

    await step('4-approvals', 'create a passkey in Settings → Devices and confirm its one-time code', 'simulated', async () => {
      await openSettings(desktop, 'Devices');
      const mine = desktop.locator('.list-row', { hasText: 'This device' }).first();
      await mine.getByRole('button', { name: 'Set up' }).click();
      const setup = desktop.getByRole('dialog', { name: 'Set up approvals on this device' });
      const activate = desktop.getByRole('dialog', { name: 'Activate passkey (step 2 of 2)' });
      const pairAgain = desktop.getByRole('dialog', { name: "This device can't approve yet" });
      await setup.or(activate).or(pairAgain).first().waitFor();
      if (await pairAgain.isVisible()) {
        await pairAgain.getByRole('button', { name: 'Use a code' }).click();
        await setup.or(activate).first().waitFor();
      }
      if (await setup.isVisible()) await setup.getByRole('button', { name: 'Create passkey' }).click();
      await activate.waitFor();
      const code = (await activate.locator('code').first().innerText()).trim();
      const confirmed = await service.fetch('/~/api/v1/auth/approval-keys/oob/confirm', { method: 'POST', body: { code } });
      if (confirmed.status !== 200) throw new Error(`approvals confirm answered ${confirmed.status}: ${confirmed.text.slice(0, 200)}`);
      await activate.waitFor({ state: 'hidden' });
      await mine.getByText('Approves with a passkey').waitFor();
      return { note: 'Chromium virtual authenticator; the code goes to the endpoint `lucidos approvals confirm` calls' };
    });
    await step('4-approvals', 'permission card refuses a cookie-only answer, then takes the signed Allow', 'simulated', async () => {
      const cookieOnly = {};
      await desktop.route('**/api/v1/command-permission/consent', async route => {
        const request = route.request();
        const replay = await desktop.context().request.post(request.url(), {
          data: request.postData(),
          headers: { 'content-type': 'application/json', origin },
          failOnStatusCode: false,
        });
        cookieOnly.status = replay.status();
        cookieOnly.body = (await replay.text()).slice(0, 300);
        await route.continue();
      });
      await sendPrompt(desktop, PUBLISH_REQUEST);
      const allow = desktop.getByRole('button', { name: 'Allow this command once' }).locator('visible=true').first();
      await allow.waitFor({ timeout: LONG });
      const signed = desktop.waitForResponse(r => r.url().endsWith('/api/v1/command-permission/consent'), { timeout: LONG });
      await allow.click();
      const answer = await signed;
      await desktop.unroute('**/api/v1/command-permission/consent');
      if (cookieOnly.status !== 403 || !cookieOnly.body.includes('approval_attestation_required')) {
        throw new Error(`cookie-only answer got ${cookieOnly.status}: ${cookieOnly.body}`);
      }
      if (!answer.ok()) throw new Error(`signed Allow answered ${answer.status()}`);
      await waitForText(desktop, PUBLISHED_REPLY);
      return { cookieOnly, signedStatus: answer.status() };
    });

    await step('5-second-device', 'phone waits for Allow, desktop allows it', 'real', async () => {
      await submitPairing(phone, PHONE_LABEL);
      await phone.getByRole('heading', { name: 'Waiting for your Allow' }).waitFor();
      await openSettings(desktop, 'Access');
      const row = desktop.locator('.list-row', { hasText: `${PHONE_LABEL} wants to pair` });
      await row.getByRole('button', { name: 'Allow', exact: true }).click();
      await phone.getByRole('button', { name: /Open Journeys/ }).waitFor({ timeout: LONG });
      if (!(await sessionOf(phone)).paired) throw new Error('phone session is not paired after Allow');
      await expectRequest('allow-pairing', 'desktop', 'POST', /^\/~\/api\/v1\/auth\/pairing-requests\/[^/]+\/allow$/);
    });
    const stranger = await newPage(chrome, 'stranger', 'desktop-chromium');
    await step('5-second-device', "a third browser gets Don't allow and stays unpaired", 'real', async () => {
      await stranger.goto(`${origin}/~/`);
      await submitPairing(stranger, STRANGER_LABEL);
      await stranger.getByRole('heading', { name: 'Waiting for your Allow' }).waitFor();
      const row = desktop.locator('.list-row', { hasText: `${STRANGER_LABEL} wants to pair` });
      await row.getByRole('button', { name: "Don't allow" }).click();
      await row.waitFor({ state: 'detached', timeout: SHORT });
      await stranger.getByRole('heading', { name: 'Waiting for your Allow' }).waitFor({ state: 'hidden', timeout: SHORT });
      if ((await sessionOf(stranger)).paired) throw new Error('declined browser is paired');
    });

    await step('6-revocation', 'desktop revokes the phone', 'real', async () => {
      await openSettings(desktop, 'Devices');
      await desktop.getByRole('button', { name: `Actions for ${PHONE_LABEL}` }).click();
      await desktop.getByRole('menuitem', { name: 'Revoke access' }).click();
      await desktop.getByRole('dialog').getByRole('button', { name: 'Revoke', exact: true }).click();
      await desktop.getByText(`${PHONE_LABEL} can no longer reach this workspace`).first().waitFor();
      await phone.reload();
      await phone.getByRole('heading', { name: 'Install Lucidos first' }).waitFor();
      const old = await phone.context().request.get(`${origin}/~/api/v1/control/workspaces`, { failOnStatusCode: false });
      if (old.status() < 400) throw new Error(`revoked phone cookie still reads the workspace list (${old.status()})`);
      await expectRequest('revoke', 'desktop', 'DELETE', /^\/~\/api\/v1\/auth\/devices\/[^/]+$/);
      return { oldCookieStatus: old.status() };
    });

    const before = { files: hashTree(workspaceDir(slug)), threads: await threadIds(slug) };
    await step('7-restart', 'stop with verified release, then resume the same scope', 'real', async () => {
      report.timings.stopMs = await service.stop();
      service.start({ resume: true });
      report.timings.resumeHealthyMs = await service.waitHealthy();
    });
    await step('7-restart', 'desktop stays paired, phone stays revoked, data remains', 'real', async () => {
      await desktop.goto(`${origin}/${slug}/`);
      await waitEngineHealthy(slug);
      if (!(await sessionOf(desktop)).paired) throw new Error('desktop lost its pairing across the restart');
      await phone.goto(`${origin}/~/`);
      await phone.getByRole('heading', { name: 'Install Lucidos first' }).waitFor();
      const threads = await threadIds(slug);
      if (!before.threads.every(id => threads.includes(id))) throw new Error('a thread is missing after the restart');
      const saved = findFile(workspaceDir(slug), PLAN_NAME);
      if (!saved || readFileSync(saved, 'utf8') !== PLAN_TEXT) throw new Error('artifact changed across the restart');
      await waitForText(desktop, SAVED_REPLY, SHORT).catch(async () => {
        await desktop.locator('[data-thread-nav]:not([data-draft-id])').first().click();
        await waitForText(desktop, SAVED_REPLY);
      });
      return { threads: threads.length };
    });
    await step('7-restart', 'the model reads the saved artifact through read_file', 'simulated', async () => {
      await sendPrompt(desktop, FOLLOW_UP);
      await waitForText(desktop, `${QUOTED_PREFIX} Saturday: long walk`);
    });

    const sealDir = await mkdtemp(join(parent, 'seal.'));
    const stamp = new Date().toISOString().replace(/[-:]/g, '').replace('T', '-').slice(0, 15);
    let sealed;
    let wrongKey;
    await step('8-recovery', 'seal an encrypted archive of the workspace', 'real', async () => {
      sealed = seal(join(sealDir, `lucidos-backup-${slug}-${stamp}.age`));
      wrongKey = seal(join(sealDir, `other-${stamp}.age`)).backup_key;
      return { archive: sealed.archive, bytes: statSync(sealed.archive).size };
    });
    await step('8-recovery', 'restore from backup under a new name', 'real', async () => {
      const result = await restoreThroughPicker(desktop, sealed.archive, sealed.backup_key, RESTORED_NAME);
      if (result.state !== 'completed') throw new Error(`restore ended ${result.state}: ${result.text}`);
      await dismissRestoreBanner(desktop);
      restoredSlug = (await workspaceList()).find(w => w.name === RESTORED_NAME)?.id;
      if (!restoredSlug) throw new Error('restored workspace is not registered');
      await waitEngineHealthy(restoredSlug);
      const original = readFileSync(findFile(workspaceDir(slug), PLAN_NAME), 'utf8');
      const restoredFile = findFile(workspaceDir(restoredSlug), PLAN_NAME);
      if (!restoredFile || readFileSync(restoredFile, 'utf8') !== original) throw new Error('restored artifact differs');
      const [mine, theirs] = [await threadIds(slug), await threadIds(restoredSlug)];
      if (!mine.every(id => theirs.includes(id))) throw new Error('restored workspace lacks a thread record');
      await expectRequest('restore', 'desktop', 'POST', /^\/~\/api\/v1\/control\/workspaces\/restore$/);
      return { restoredSlug, banner: result.text, threads: theirs.length };
    });
    const intact = async () => ({
      workspaces: await workspaceList(),
      files: Object.fromEntries([slug, restoredSlug].map(id => [id, hashTree(workspaceDir(id))])),
      threads: Object.fromEntries(await Promise.all([slug, restoredSlug].map(async id => [id, await threadIds(id)]))),
    });
    const baseline = await intact();
    const truncated = join(sealDir, `truncated-${stamp}.age`);
    copyFileSync(sealed.archive, truncated);
    truncateSync(truncated, Math.floor(statSync(truncated).size / 2));
    for (const [name, archive, key, message] of [
      ['a wrong key fails with its message', sealed.archive, wrongKey, 'this backup key does not open this archive'],
      ['a truncated archive fails with its message', truncated, sealed.backup_key, 'the archive is damaged or incomplete'],
    ]) {
      await step('8-recovery', name, 'real', async () => {
        const result = await restoreThroughPicker(desktop, archive, key, `${RESTORED_NAME} again`);
        if (result.state !== 'failed' || !result.text.includes(message)) throw new Error(`restore ended ${result.state}: ${result.text}`);
        await dismissRestoreBanner(desktop);
        const after = await intact();
        if (JSON.stringify(after) !== JSON.stringify(baseline)) throw new Error('a failed restore changed workspaces, files or records');
        return { banner: result.text };
      });
    }
  } finally {
    clearInterval(sampler);
    for (const [name, traffic] of Object.entries(traffics)) {
      report.offOrigin.push(...traffic.offOrigin.map(url => ({ page: name, url })));
      report.refused.push(...refusedResponses(traffic, tolerated).map(r => ({ page: name, ...r })));
    }
  }
}

function tolerated(response) {
  if (response.bootSplash && response.status === 503 && [slug, restoredSlug].some(id => response.path === `/${id}/`)) return true;
  if (response.path === '/~/api/v1/auth/session' && response.status === 401) return true;
  if (response.path === '/~/api/v1/auth/pair' && response.status === 403) return true;
  if (response.path.endsWith('/api/v1/command-permission/consent') && response.status === 403) return true;
  return false;
}

let failure = null;
try {
  service.start();
  await journeys();
} catch (error) {
  failure = error;
} finally {
  for (const browser of browsers) await browser.close().catch(() => {});
  if (fake) {
    report.fakeModel = {
      baseUrl: fake.baseUrl,
      requests: fake.requests.map(({ toolResult, ...r }) => ({ ...r, toolResult: toolResult && { name: toolResult.name, bytes: toolResult.content.length } })),
      scriptErrors: fake.scriptErrors,
      unusedSteps: fake.unusedSteps(),
    };
    await fake.close();
  }
  if (service.child) {
    try {
      report.timings.finalStopMs = await service.stop();
    } catch (error) {
      failure ??= error;
    }
  }
  const problems = [];
  if (failure) problems.push(failure.message);
  if (report.offOrigin.length) problems.push(`${report.offOrigin.length} off-origin browser requests`);
  if (report.refused.length) problems.push(`${report.refused.length} refused same-origin responses`);
  if (report.fakeModel?.scriptErrors.length) problems.push(`fake model script errors: ${report.fakeModel.scriptErrors.join('; ')}`);
  if (report.fakeModel?.unusedSteps.length) problems.push(`fake model steps never ran: ${report.fakeModel.unusedSteps.join(', ')}`);
  report.problems = problems;
  report.ok = problems.length === 0;
  report.finishedAt = new Date().toISOString();
  await writeFile(join(args.out, 'journeys-report.json'), JSON.stringify(report, null, 2));
  for (const problem of problems) console.log(`FAIL ${problem}`);
  for (const r of report.refused) console.log(`  refused ${r.page}: ${r.type} ${r.method} ${r.path} ${r.status}`);
  if (report.ok) rmSync(parent, { recursive: true, force: true });
  else console.log(`disposable storage and logs retained: ${parent}`);
  console.log(`${report.ok ? 'PASS' : 'FAIL'} packaged journeys; report ${join(args.out, 'journeys-report.json')}`);
  process.exitCode = report.ok ? 0 : 1;
}
