import { randomUUID } from 'node:crypto';
import type { Page } from '@playwright/test';
import {
  cleanupCCThread, cleanupFileFromMain, createCCThreadWithChange, projectOpenCard, psqlIn, seedThreadRow,
} from './db-helpers';
import {
  clickChangeAction, gotoWithRetry, reloadInSameWindow, sendMessage, waitForVisibleInput, waitForWorkspaceReady,
} from './helpers';
import { HOME, LOCAL, PAGE_DEVICE, PAIRED, RELAYED_DEVICE, expect, test, type Workspaces } from './two-workspaces';

test.use({ reducedMotion: 'no-preference' });

interface Target { route: string; name?: string; threadId?: string; reenter?: boolean }

declare global {
  interface Window {
    __openInWorkspace?: (target: Target) => Promise<void>;
    __samePage?: boolean;
  }
}

function seedThread(database: string, id: string, title: string, answer: string): void {
  const now = new Date().toISOString();
  const message = randomUUID();
  let second = 0;
  const at = () => new Date(Date.now() - 60_000 + 1_000 * second++).toISOString();
  const row = (eventId: string, type: string, payload: object) =>
    `('${eventId}', '${type}', '${JSON.stringify(payload)}'::jsonb, '${at()}', 'thread', '${id}', '${id}')`;
  psqlIn(database, [
    seedThreadRow({ id, title, now, archiveState: 'inbox' }),
    `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES
      ${row(message, 'MessageReceived', { text: `Question in ${title}`, mode: 'human', channel: 'chat' })},
      ${row(randomUUID(), 'TextStreamed', { text: answer, request_event_id: message })},
      ${row(randomUUID(), 'ResponseGenerated', { text: answer, images: [], request_event_id: message })}`,
  ].join(';\n'));
}

function seedSharedThread({ homeDb, secondDb }: Workspaces): string {
  const id = randomUUID();
  seedThread(homeDb, id, 'Shared in alpha', 'The answer alpha gave.');
  seedThread(secondDb, id, 'Shared in bravo', 'The answer bravo gave.');
  return id;
}

async function openHome(page: Page, { gateway }: Workspaces, threadId: string): Promise<void> {
  await gotoWithRetry(page, `${gateway.origin}/${HOME}/#thread=${threadId}`);
  await waitForWorkspaceReady(page);
  await expect(answer(page, 'alpha')).toBeVisible();
  await page.evaluate(() => { window.__samePage = true; });
}

function answer(page: Page, workspace: string) {
  return page.getByText(`The answer ${workspace} gave.`).filter({ visible: true }).first();
}

function open(page: Page, target: Target): Promise<void> {
  return page.evaluate((to) => { void window.__openInWorkspace!(to); }, target);
}

async function expectSamePage(page: Page): Promise<void> {
  expect(await page.evaluate(() => window.__samePage)).toBe(true);
  expect(new URL(page.url()).pathname).toBe(`/${HOME}/`);
}

const LEAVE_QUESTION = 'Leave this workspace?';

test('a switch shows the other workspace on the same page, and comes back', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  const input = await waitForVisibleInput(page);
  await input.fill('Typed in alpha');

  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await expect(answer(page, 'alpha')).toHaveCount(0);
  await expectSamePage(page);
  await expect(await waitForVisibleInput(page)).toHaveValue('');
  await (await waitForVisibleInput(page)).fill('Typed in bravo');

  const mark = gateway.seen.length;
  await open(page, { route: HOME, threadId });
  await expect(answer(page, 'alpha')).toBeVisible();
  await expectSamePage(page);
  await expect(await waitForVisibleInput(page)).toHaveValue('Typed in alpha');
  expect(gateway.requestsTo(HOME, mark).length).toBeGreaterThan(0);

  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await expect(await waitForVisibleInput(page)).toHaveValue('Typed in bravo');

  const scripts = gateway.requestsTo(LOCAL).filter(({ path }) => /\.(js|css|html)(\?|$)/.test(path) || path === '/');
  expect(scripts).toEqual([]);
});

test('each route carries its own device id', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: PAIRED, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await (await waitForVisibleInput(page)).fill('Typed in the paired workspace');
  await expect.poll(() => gateway.requestsTo(PAIRED).filter(({ method }) => method !== 'GET').length).toBeGreaterThan(0);
  await open(page, { route: HOME, threadId });
  await expect(answer(page, 'alpha')).toBeVisible();

  const idsOf = (route: string) => [...new Set(gateway.requestsTo(route)
    .filter(({ path }) => path.startsWith('/api/v1/'))
    .map(({ deviceId }) => deviceId)
    .filter((id) => id !== null))];
  expect(idsOf(PAIRED)).toEqual([RELAYED_DEVICE]);
  expect(idsOf(HOME)).toEqual([PAGE_DEVICE]);
});

test('after a switch only page jobs still ask the home workspace', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await page.waitForTimeout(1_000);
  const mark = gateway.seen.length;
  await page.evaluate(() => { window.dispatchEvent(new Event('focus')); });
  await page.waitForTimeout(6_000);
  const api = gateway.requestsTo(HOME, mark).filter(({ path }) => path.startsWith('/api/v1/'));
  const pageJobs = /^\/api\/v1\/(health|build-id)/;
  expect(api.filter(({ path }) => !pageJobs.test(path))).toEqual([]);
});

test('a reload opens the thread of the other workspace again', async ({ page, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await reloadInSameWindow(page);
  await waitForWorkspaceReady(page);
  await expect(answer(page, 'bravo')).toBeVisible();
  expect(new URL(page.url()).pathname).toBe(`/${HOME}/`);

  workspaces.gateway.stopAnswering(LOCAL);
  await reloadInSameWindow(page);
  await waitForWorkspaceReady(page);
  await expect(answer(page, 'alpha')).toBeVisible();
});

test('a workspace that does not answer leaves the open thread as it was', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await (await waitForVisibleInput(page)).fill('Kept text');
  gateway.stopAnswering(LOCAL);
  await open(page, { route: LOCAL, name: 'bravo', threadId });
  const toast = page.locator('.toast').filter({ hasText: 'bravo is not answering' });
  await expect(toast).toBeVisible();
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(await waitForVisibleInput(page)).toHaveValue('Kept text');
  gateway.answer(LOCAL, null);
  await toast.getByRole('button', { name: 'Try again' }).click();
  await expect(answer(page, 'bravo')).toBeVisible();
  await expectSamePage(page);
});

const TOO_NEW = { min: 9_000, max: 9_001, capabilities: [] };

test('a workspace this client cannot speak to opens as its own page', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  gateway.changeHealth(LOCAL, { workspace_client: TOO_NEW });
  await open(page, { route: LOCAL, threadId });
  await page.waitForURL((url) => url.pathname === `/${LOCAL}/`);
  await expect(answer(page, 'bravo')).toBeVisible();
});

test('a bound workspace that stops fitting says so in the thread pane', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  gateway.changeHealth(LOCAL, { workspace_client: TOO_NEW });
  await page.evaluate(() => { window.dispatchEvent(new Event('focus')); });
  await expect(page.getByText('needs an update').filter({ visible: true })).toBeVisible();
  await expectSamePage(page);
  await page.getByRole('button', { name: 'Open its page' }).filter({ visible: true }).click();
  await page.waitForURL((url) => url.pathname === `/${LOCAL}/`);
});

test('text its workspace did not save asks before leaving', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  gateway.stopAnswering(LOCAL);
  await (await waitForVisibleInput(page)).fill('Not saved anywhere else');

  await open(page, { route: HOME, threadId });
  const question = page.getByRole('dialog').filter({ hasText: LEAVE_QUESTION });
  await expect(question).toContainText('is not saved yet');
  await question.getByRole('button', { name: 'Stay' }).click();
  await expect(question).toHaveCount(0);
  await expect(await waitForVisibleInput(page)).toHaveValue('Not saved anywhere else');
  await expectSamePage(page);

  await open(page, { route: HOME, threadId });
  await question.getByRole('button', { name: 'Leave anyway' }).click();
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(await waitForVisibleInput(page)).toHaveValue('');
  await expectSamePage(page);
});

test('an address opened while another workspace is bound means the home workspace', async ({ page, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await page.evaluate((id) => { window.location.hash = `#thread=${id}`; }, threadId);
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(answer(page, 'bravo')).toHaveCount(0);
  await expectSamePage(page);
});

test('the last tap wins', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  const release = gateway.hold(LOCAL, /^\/api\/v1\/health/);
  await open(page, { route: LOCAL, threadId });
  await open(page, { route: PAIRED, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  release();
  await page.waitForTimeout(500);
  expect(gateway.requestsTo(LOCAL).every(({ path }) => path.startsWith('/api/v1/health'))).toBe(true);
  await expectSamePage(page);
});

test('another build in the other workspace asks for no refresh', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  gateway.changeHealth(LOCAL, { build_id: 'another-build', frontend_build_id: 'another-build' });
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  await page.evaluate(() => { window.dispatchEvent(new Event('focus')); });
  await page.waitForTimeout(3_000);
  await expect(page.locator('.toast').filter({ hasText: /refresh|new version/i })).toHaveCount(0);
  await expectSamePage(page);
});

test('a message still on its way stays with its own workspace', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  const chat = /^\/api\/v1\/chat/;
  const release = gateway.hold(HOME, chat);
  await sendMessage(page, 'Say exactly: "sent from alpha"');
  await expect.poll(() => gateway.requestsTo(HOME).filter(({ path }) => chat.test(path)).length).toBe(1);

  await open(page, { route: LOCAL, threadId });
  const question = page.getByRole('dialog').filter({ hasText: LEAVE_QUESTION });
  await question.getByRole('button', { name: 'Leave anyway' }).click();
  await expect(answer(page, 'bravo')).toBeVisible();
  const mark = gateway.seen.length;
  release();
  await page.waitForTimeout(2_000);
  expect(gateway.requestsTo(LOCAL).filter(({ path }) => chat.test(path))).toEqual([]);
  expect(gateway.requestsTo(HOME, mark).filter(({ method }) => method !== 'GET')).toEqual([]);
  await expect(page.getByText('sent from alpha').filter({ visible: true })).toHaveCount(0);

  await open(page, { route: HOME, threadId });
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(page.locator('.initiator-panel-user .initiator-body:visible').filter({ hasText: 'sent from alpha' })).toHaveCount(1);
});

test('a bound workspace that stops keeps its thread and never opens the picker', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  gateway.stopAnswering(LOCAL);
  await page.evaluate(() => { window.dispatchEvent(new Event('focus')); });
  await page.waitForTimeout(12_000);
  await expect(answer(page, 'bravo')).toBeVisible();
  await expectSamePage(page);
});

test('the same workspace can be left and entered again', async ({ page, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await (await waitForVisibleInput(page)).fill('Still here');
  const took = await page.evaluate(async (to) => {
    const started = performance.now();
    await window.__openInWorkspace!(to);
    while (!document.body.innerText.includes('The answer alpha gave.')) await new Promise(requestAnimationFrame);
    return performance.now() - started;
  }, { route: HOME, threadId, reenter: true });
  test.info().annotations.push({ type: 'switch-ms', description: String(Math.round(took)) });
  console.log(`[switch] readable after ${Math.round(took)} ms`);
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(await waitForVisibleInput(page)).toHaveValue('Still here');
  await expectSamePage(page);
});

function seedQuestion(database: string, threadId: string, toolUseId: string): void {
  const question = JSON.stringify({
    tool_use_id: toolUseId, cc_session_id: '', channel: 'claude_code', multi_select: false,
    question: 'Which one?', options: [{ id: 'one', label: 'Option one' }, { id: 'two', label: 'Option two' }],
  });
  psqlIn(database, [
    `UPDATE thread_summaries SET status = 'waiting_for_user_answer', source = 'claude_code', is_coding_agent = true WHERE thread_id = '${threadId}'`,
    projectOpenCard(`INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES
      ('${randomUUID()}', 'UserQuestionAsked', '${question}'::jsonb, '${new Date().toISOString()}', 'thread', '${threadId}', '${threadId}')`),
  ].join(';\n'));
}

function answersTo(database: string, toolUseId: string): string {
  return psqlIn(database, `SELECT COUNT(*) FROM events WHERE event_type = 'UserQuestionAnswered' AND payload->>'tool_use_id' = '${toolUseId}'`);
}

test('an answer still on its way reaches only its own workspace', async ({ page, workspaces }) => {
  const { gateway, homeDb, secondDb } = workspaces;
  const threadId = seedSharedThread(workspaces);
  const toolUseId = `tu-switch-${randomUUID().slice(0, 8)}`;
  seedQuestion(homeDb, threadId, toolUseId);
  seedQuestion(secondDb, threadId, toolUseId);
  await openHome(page, workspaces, threadId);
  const path = /\/answer-question$/;
  const release = gateway.hold(HOME, path);
  const card = page.locator(`.question-body[data-tool-use-id="${toolUseId}"]:visible`);
  await card.locator('.question-option').nth(1).click();
  await expect.poll(() => gateway.requestsTo(HOME).filter((seen) => path.test(seen.path)).length).toBe(1);

  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  release();
  await expect.poll(() => answersTo(homeDb, toolUseId)).toBe('1');
  await expect(card.locator('.question-option')).toHaveCount(2);
  await expect(page.locator('.question-body-answered:visible')).toHaveCount(0);
  expect(gateway.requestsTo(LOCAL).filter((seen) => path.test(seen.path))).toEqual([]);
  expect(answersTo(secondDb, toolUseId)).toBe('0');

  await open(page, { route: HOME, threadId });
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(page.locator('.question-body-answered:visible .question-option-selected')).toContainText('Option two');
  await expectSamePage(page);
});

test('an Apply still on its way reaches only its own workspace', async ({ page, workspaces }) => {
  const { gateway, homeDb, secondDb } = workspaces;
  const suffix = `switch-${randomUUID().slice(0, 8)}`;
  const { threadId, changeId, branch, file } = createCCThreadWithChange('Switch during Apply', suffix);
  try {
    seedThread(secondDb, threadId, 'Shared in bravo', 'The answer bravo gave.');
    await gotoWithRetry(page, `${gateway.origin}/${HOME}/#thread=${threadId}`);
    await waitForWorkspaceReady(page);
    await page.evaluate(() => { window.__samePage = true; });
    const path = /^\/api\/v1\/claude-code\/apply-now/;
    const release = gateway.hold(HOME, path);
    await clickChangeAction(page, 'Apply');
    await expect.poll(() => gateway.requestsTo(HOME).filter((seen) => path.test(seen.path)).length).toBe(1);

    await open(page, { route: LOCAL, threadId });
    await expect(answer(page, 'bravo')).toBeVisible();
    release();
    await expect.poll(() => psqlIn(homeDb, `SELECT status FROM changes WHERE id = '${changeId}'`), { timeout: 15_000 }).toBe('applied');
    expect(gateway.requestsTo(LOCAL).filter((seen) => path.test(seen.path))).toEqual([]);
    await expect(answer(page, 'bravo')).toBeVisible();
    await expectSamePage(page);
    cleanupFileFromMain(file, suffix);
  } finally {
    cleanupCCThread(threadId, changeId, branch, file);
  }
});

const PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
  'base64',
);

async function attachImage(page: Page): Promise<void> {
  await page.locator('.prompt-input-container input[type="file"][accept^="image/*"]').first()
    .setInputFiles({ name: 'photo.png', mimeType: 'image/png', buffer: PNG });
}

const BLOBS = /^\/api\/v1\/threads\/[^/]+\/blobs/;

test('a waiting upload stays with its own workspace and comes back there', async ({ page, workspaces }) => {
  const { gateway } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  const release = gateway.hold(HOME, BLOBS);
  await attachImage(page);
  await expect(page.locator('.image-preview-pending:visible')).toHaveCount(1);
  await expect.poll(() => gateway.requestsTo(HOME).filter(({ path }) => BLOBS.test(path)).length).toBeGreaterThan(0);

  await open(page, { route: LOCAL, threadId });
  const question = page.getByRole('dialog').filter({ hasText: LEAVE_QUESTION });
  await expect(question).toContainText('An upload is running');
  await question.getByRole('button', { name: 'Leave anyway' }).click();
  await expect(answer(page, 'bravo')).toBeVisible();
  await expect(page.locator('.image-preview-pending:visible, .image-preview-item:visible')).toHaveCount(0);
  release();
  await page.waitForTimeout(1_000);
  expect(gateway.requestsTo(LOCAL).filter(({ path }) => BLOBS.test(path))).toEqual([]);

  await open(page, { route: HOME, threadId });
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(page.locator('.image-preview-item:visible')).toHaveCount(1);
  await expect(page.locator('.image-preview-pending:visible')).toHaveCount(0);
  await expectSamePage(page);
});

async function leaveWithUnsentMessage(page: Page, workspaces: Workspaces, threadId: string): Promise<void> {
  const { gateway } = workspaces;
  gateway.answer(HOME, (path) => path.startsWith('/api/v1/chat') ? 'refuse' : undefined);
  await sendMessage(page, 'Never reached alpha');
  await open(page, { route: LOCAL, threadId });
  const question = page.getByRole('dialog').filter({ hasText: LEAVE_QUESTION });
  await expect(question).toContainText('is not saved yet');
  await question.getByRole('button', { name: 'Leave anyway' }).click();
  await expect(answer(page, 'bravo')).toBeVisible();
  await expect(page.getByText('Never reached alpha').filter({ visible: true })).toHaveCount(0);
}

async function expectNotSent(page: Page): Promise<void> {
  const notice = page.locator('blockquote').filter({ hasText: 'Never reached alpha', visible: true });
  await expect(notice).toHaveCount(1);
  await expect(page.getByRole('button', { name: 'Retry' }).filter({ visible: true })).toHaveCount(1);
}

test('an unsent message comes back on return, in the same page', async ({ page, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await leaveWithUnsentMessage(page, workspaces, threadId);
  await open(page, { route: HOME, threadId });
  await expect(answer(page, 'alpha')).toBeVisible();
  await expectNotSent(page);
  await expectSamePage(page);
});

test('another tab can recover what was left unsent', async ({ page, context, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await leaveWithUnsentMessage(page, workspaces, threadId);
  const other = await context.newPage();
  await openHome(other, workspaces, threadId);
  await expectNotSent(other);
});

test('a restored snapshot of the bound workspace reloads the page onto the same thread', async ({ page, workspaces }) => {
  const { gateway, secondDb } = workspaces;
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await open(page, { route: LOCAL, threadId });
  await expect(answer(page, 'bravo')).toBeVisible();
  const compose = /^\/api\/v1\/threads\/[^/]+\/compose/;
  const mark = gateway.seen.length;
  await (await waitForVisibleInput(page)).fill('Typed before the restore');
  await expect.poll(() => gateway.requestsTo(LOCAL, mark).some(({ method, path }) => method === 'PUT' && compose.test(path))).toBe(true);
  try {
    psqlIn(secondDb, `INSERT INTO snapshot_restore_boundary (singleton, restore_id, snapshot, restored_at, event_sequence)
      VALUES (TRUE, '${randomUUID()}', 'fixture', NOW(), 0)`);
    gateway.cutConnections(LOCAL);
    await expect.poll(() => page.evaluate(() => window.__samePage ?? false).catch(() => true), { timeout: 20_000 }).toBe(false);
    await waitForWorkspaceReady(page);
    await expect(answer(page, 'bravo')).toBeVisible();
    await expect(await waitForVisibleInput(page)).toHaveValue('Typed before the restore');
    expect(new URL(page.url()).pathname).toBe(`/${HOME}/`);
  } finally {
    psqlIn(secondDb, 'DELETE FROM snapshot_restore_boundary');
  }
});

test('the header keeps its place while the other workspace is being entered', async ({ page, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  const header = page.locator('header.app-header');
  let reads = 0;
  let release!: () => void;
  const held = new Promise<void>((resolve) => { release = resolve; });
  await page.route('**/~/api/v1/auth/session', async (route) => {
    reads += 1;
    if (reads === 1) {
      await route.abort();
      return;
    }
    await held;
    await route.fallback();
  });
  await open(page, { route: LOCAL, threadId });
  await expect(page.locator('.thread-skeleton-overlay:visible')).toHaveCount(1);
  await expect(header).toHaveAttribute('aria-hidden', 'true');
  expect((await header.boundingBox())!.height).toBeGreaterThan(40);
  release();
  await expect(answer(page, 'bravo')).toBeVisible();
  await expectSamePage(page);
});

test('a frontend preview can try the switch with a button', async ({ page, workspaces }) => {
  const threadId = seedSharedThread(workspaces);
  await openHome(page, workspaces, threadId);
  await expect(page.locator('.switch-trial-btn')).toHaveCount(0);
  workspaces.gateway.asPreview = true;
  await page.goto('about:blank');
  await openHome(page, workspaces, threadId);
  await (await waitForVisibleInput(page)).fill('Kept through the trial');
  const button = page.locator('.switch-trial-btn');
  await button.click();
  await expect(button).toHaveText(/^Readable after \d+ ms$/);
  await expect(answer(page, 'alpha')).toBeVisible();
  await expect(await waitForVisibleInput(page)).toHaveValue('Kept through the trial');
  await expectSamePage(page);
});
