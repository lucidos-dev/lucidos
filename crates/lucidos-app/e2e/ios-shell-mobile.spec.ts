import { randomUUID } from 'crypto';
import { test, expect, request as pwRequest, type Page } from './fixtures';
import {
  assertHealthy,
  clickThreadRow,
  ensureOnThreadPane,
  getBaseUrl,
  navigateToApp,
  openSettingsView,
  openThreadDrawer,
  waitForPaneAtRest,
} from './helpers';
import { psql, seedChatThread } from './db-helpers';
import { IOS_SHELL_EVENT, IOS_SHELL_HANDLER } from '../src/utils/iosShell';

test.use({ reducedMotion: 'no-preference' });

const APPROVAL_WIRE = {
  keyHeader: 'x-lucidos-approval-key-id',
  reason: 'approval_attestation_required',
};

const SECRET = 'ldp_abcdefghijklmnopqrstuvwxyz';
const KEYBOARD_PX = 336;
const MOVE_MS = 500;
const PROMPT = '.mobile-swipe-pane .prompt-area';

interface ShellWindow {
  shellPosted: { type: string; [field: string]: unknown }[];
}

async function installShell(page: Page, secret: string | null = null): Promise<void> {
  await page.addInitScript(({ handler, event, secret }) => {
    if (window.top !== window) return;
    Object.defineProperty(navigator, 'standalone', { configurable: true, value: true });
    const posted: ShellWindow['shellPosted'] = [];
    (window as unknown as ShellWindow).shellPosted = posted;
    const answer = (type: string) => {
      if (type === 'page-ready') return { type: 'shell-ready', server: location.origin };
      if (type === 'pairing-secret-requested') return { type: 'pairing-secret', secret };
      return { type: 'accepted' };
    };
    const postMessage = async (message: ShellWindow['shellPosted'][number]) => {
      posted.push(message);
      if (message.type === 'keyboard-owned') {
        const detail = { type: 'keyboard-changed', height: 0, duration_ms: 0 };
        window.dispatchEvent(new CustomEvent(event, { detail }));
      }
      return answer(message.type);
    };
    Object.defineProperty(window, 'webkit', {
      configurable: true,
      value: { messageHandlers: { [handler]: { postMessage } } },
    });
  }, { handler: IOS_SHELL_HANDLER, event: IOS_SHELL_EVENT, secret });
}

function posted(page: Page): Promise<ShellWindow['shellPosted']> {
  return page.evaluate(() => (window as unknown as ShellWindow).shellPosted);
}

async function servePicker(page: Page): Promise<{ redeemed: string[] }> {
  const redeemed: string[] = [];
  await page.route('**/~/**', async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname === '/~/api/v1/auth/pair') {
      redeemed.push(request.postDataJSON().code);
      await route.fulfill({ json: { paired: true, approval_setup: true } });
    } else if (url.pathname.startsWith('/~/api/v1/')) {
      const reads: Record<string, unknown> = {
        'auth/session': { paired: redeemed.length > 0 },
        'control/workspaces': {
          workspaces: [{ id: 'example', name: 'Example Workspace', port: 5301, health: 'unhealthy', autostart: false }],
        },
        'remote-workspaces': [],
        'control/restore-status': { status: 'idle' },
        'control/gateway/status': { build_id: 'test', update_available: false },
        'control/trash': [],
      };
      await route.fulfill({ json: reads[url.pathname.slice('/~/api/v1/'.length)] ?? {} });
    } else if (request.isNavigationRequest()) {
      const response = await route.fetch({ url: new URL('/', url).toString() });
      const body = (await response.text())
        .replace('<head>', '<head><base href="/~/">')
        .replace(/<meta name="lucidos-(?:workspace-id|gateway-port)"[^>]*>/g, '');
      await route.fulfill({ response, body });
    } else {
      url.pathname = url.pathname.slice('/~'.length);
      await route.fulfill({ response: await route.fetch({ url: url.toString() }) });
    }
  });
  return { redeemed };
}

function dropThread(threadId: string): void {
  psql([
    `DELETE FROM events WHERE aggregate_id = '${threadId}'`,
    `DELETE FROM thread_summaries WHERE thread_id = '${threadId}'`,
  ].join(';\n'));
}

interface KeyboardMove {
  bottoms: number[];
  heightWrites: number;
}

function moveKeyboard(page: Page, height: number): Promise<KeyboardMove> {
  return page.evaluate(async ({ event, prompt, height, durationMs }) => {
    const root = document.documentElement;
    const bottom = () => document.querySelector(prompt)!.getBoundingClientRect().bottom;
    const appHeight = () => root.style.getPropertyValue('--app-height');
    let last = appHeight();
    let heightWrites = 0;
    const observer = new MutationObserver(() => {
      if (appHeight() === last) return;
      last = appHeight();
      heightWrites += 1;
    });
    observer.observe(root, { attributes: true, attributeFilter: ['style'] });
    const bottoms = [bottom()];
    const detail = { type: 'keyboard-changed', height, duration_ms: durationMs };
    window.dispatchEvent(new CustomEvent(event, { detail }));
    const end = performance.now() + durationMs * 2;
    while (performance.now() < end) {
      await new Promise((resolve) => requestAnimationFrame(resolve));
      bottoms.push(bottom());
    }
    observer.disconnect();
    return { bottoms, heightWrites };
  }, { event: IOS_SHELL_EVENT, prompt: PROMPT, height, durationMs: MOVE_MS });
}

function expectOneSmoothMove({ bottoms, heightWrites }: KeyboardMove, from: number, to: number): void {
  const travelled = bottoms.map((y) => (y - from) / (to - from));
  expect(travelled[0], 'the composer was not at its start').toBeCloseTo(0, 1);
  expect(travelled.at(-1), 'the composer did not land').toBeCloseTo(1, 1);
  expect(travelled.some((part) => part > 0.05 && part < 0.95), 'the composer jumped').toBe(true);
  const largestStepBack = Math.max(0, ...travelled.slice(1).map((part, i) => travelled[i] - part));
  expect(largestStepBack, 'the composer moved back on its way').toBeLessThan(0.02);
  expect(heightWrites, 'the app laid out more than once').toBe(1);
}

test('step 6: the shell gets the pairing form, not the install page', async ({ page }) => {
  await assertHealthy(page);
  await installShell(page);
  const { redeemed } = await servePicker(page);
  await page.goto('/~/?pick');
  await expect(page.getByRole('heading', { name: 'Pair this device' })).toBeVisible();
  await expect(page.getByLabel('Pairing code', { exact: true })).toBeVisible();
  await expect(page.getByText('Install Lucidos first')).toHaveCount(0);
  expect(redeemed).toEqual([]);
});

test('step 6: a scanned secret pairs by itself', async ({ page }) => {
  await assertHealthy(page);
  await installShell(page, SECRET);
  const { redeemed } = await servePicker(page);
  await page.goto('/~/?pick');
  await expect(page.getByText('Example Workspace', { exact: true })).toBeVisible();
  expect(redeemed).toEqual([SECRET]);
  await expect(page.getByRole('button', { name: 'Create passkey' })).toHaveCount(0);
  expect(page.url()).not.toContain('ldp_');
  const stored = await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }]));
  expect(stored).not.toContain('ldp_');
});

test('step 9: the composer rises and falls with the native keyboard', async ({ page }) => {
  await assertHealthy(page);
  await installShell(page);
  const threadId = seedChatThread({ turns: 12, needles: [], title: `E2E Shell Keyboard ${randomUUID().slice(0, 8)}` });
  try {
    await page.goto(`/#thread=${threadId}`);
    await ensureOnThreadPane(page);
    await expect(page.getByText('Answer 11.')).toBeVisible();
    await waitForPaneAtRest(page);
    expect((await posted(page)).map(({ type }) => type)).toContain('keyboard-owned');

    await page.locator(`${PROMPT} [data-role="prompt-input"]`).focus();
    const screenHeight = await page.evaluate(() => window.innerHeight);
    const keysTop = screenHeight - KEYBOARD_PX;

    expectOneSmoothMove(await moveKeyboard(page, KEYBOARD_PX), screenHeight, keysTop);
    await expect(page.getByText('Answer 11.')).toBeInViewport();

    expectOneSmoothMove(await moveKeyboard(page, 0), keysTop, screenHeight);
    await expect(page.getByText('Answer 11.')).toBeInViewport();
  } finally {
    dropThread(threadId);
  }
});

test('step 12: Change server asks the shell to leave', async ({ page }) => {
  await assertHealthy(page);
  await installShell(page);
  await navigateToApp(page);
  expect(await posted(page)).toContainEqual({ type: 'change-server-shown', shown: true });
  await openSettingsView(page, 'access');
  const button = page.getByRole('button', { name: 'Change server', exact: true });
  await expect(button).toBeVisible();
  await expect(page.locator('.this-app-card')).toContainText(new URL(getBaseUrl()).host);
  await button.tap();
  await expect.poll(() => posted(page)).toContainEqual({ type: 'change-server-requested' });
  await expect(page.getByRole('dialog')).toHaveCount(0);
});

test('step 13: one session code answers a card, and the next card asks for none', async ({ page }) => {
  await assertHealthy(page);
  await installShell(page);
  const suffix = randomUUID().slice(0, 8);
  const threadId = randomUUID();
  const now = new Date().toISOString();
  psql([
    `INSERT INTO thread_summaries (thread_id, title, source, last_activity, message_count, is_saved, has_response, status, archive_state, is_coding_agent, active_children_count) VALUES ('${threadId}', 'E2E Shell Card ${suffix}', 'claude_code', '${now}', 1, false, false, 'running', 'inbox', true, 0)`,
    `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', 'MessageReceived', '{"text":"stage it","channel":"claude_code"}'::jsonb, '${now}', 'thread', '${threadId}', '${threadId}')`,
    `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', 'SessionStarted', '{"session_id":"sess-shell-${suffix}","coding_agent":"claude-code"}'::jsonb, '${now}', 'thread', '${threadId}', '${threadId}')`,
  ].join(';\n'));

  let confirmedKey: string | null = null;
  let requestedKey = '';
  let codesAsked = 0;
  let codeConfirmed = false;
  await page.route('**/~/api/v1/auth/approval-keys/**', async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('/oob/request')) {
      codesAsked += 1;
      requestedKey = route.request().postDataJSON().approval_key_id;
      await route.fulfill({ json: { confirmation_id: 'code-1', code: '1234-5678', expires_in_secs: 300 } });
    } else if (path.endsWith('/oob/status/code-1')) {
      if (codeConfirmed) confirmedKey = requestedKey;
      await route.fulfill({
        json: codeConfirmed
          ? { status: 'confirmed', approval_key_id: requestedKey, expires_at: Math.floor(Date.now() / 1000) + 3600 }
          : { status: 'pending' },
      });
    } else {
      await route.fulfill({ status: 404, json: { error: `unexpected ${path}` } });
    }
  });
  await page.route('**/api/v1/mcp/consent', async (route) => {
    const headers = route.request().headers();
    if (confirmedKey === null || headers[APPROVAL_WIRE.keyHeader] !== confirmedKey) {
      await route.fulfill({
        status: 403,
        json: { error: 'Confirm this session first.', reason: APPROVAL_WIRE.reason },
      });
      return;
    }
    await route.fallback();
  });

  const api = await pwRequest.newContext({ baseURL: getBaseUrl(), ignoreHTTPSErrors: true });
  const ask = (step: number) => api.post('/api/v1/internal/permission-prompt', {
    data: {
      thread_id: threadId,
      tool_use_id: `tu-shell-${suffix}-${step}`,
      tool_name: 'Bash',
      input: { command: `env E2E_SHELL=${suffix} python3 -B /tmp/e2e-shell-${suffix}/stage.py stage ${step}` },
    },
    timeout: 0,
  });
  const parked: Promise<unknown>[] = [];
  const allowOnce = page.getByRole('button', { name: 'Allow this permission request once' })
    .and(page.locator(':visible:not(:disabled)'));
  const codeDialog = page.getByRole('dialog', { name: 'Confirm approval session' });

  try {
    await navigateToApp(page);
    await openThreadDrawer(page);
    await clickThreadRow(page, threadId);
    await ensureOnThreadPane(page);

    const first = ask(1);
    parked.push(first.catch(() => undefined));
    await allowOnce.tap();
    await expect(codeDialog).toContainText('1234-5678');
    await expect(page.getByRole('button', { name: 'Verify with passkey' })).toHaveCount(0);
    codeConfirmed = true;
    expect((await (await first).json()).allowed).toBe(true);
    await expect(codeDialog).toHaveCount(0);

    const second = ask(2);
    parked.push(second.catch(() => undefined));
    await allowOnce.tap();
    expect((await (await second).json()).allowed).toBe(true);
    await expect(codeDialog).toHaveCount(0);
    expect(codesAsked).toBe(1);
  } finally {
    await api.dispose();
    await Promise.all(parked);
    dropThread(threadId);
  }
});
