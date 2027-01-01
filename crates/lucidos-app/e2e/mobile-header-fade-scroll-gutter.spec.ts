import { mkdirSync, rmSync, writeFileSync } from 'fs';
import { resolve } from 'path';
import { test, expect, type Page } from './fixtures';
import { WORKSPACE, createIframeAppFixture } from './db-helpers';
import { apiRequest, gotoWithRetry, waitForEventStream } from './helpers';

const APP_ID = 'e2e-cream-app';
const NOTE_DIR = 'artifacts/e2e-header-fade';
const LONG_NOTE = `${NOTE_DIR}/long-note.md`;
const SHORT_NOTE = `${NOTE_DIR}/short-note.md`;
const PHONE = { width: 390, height: 844 };

let fixture: { dir: string; cleanup: () => void } | undefined;

test.use({ viewport: PHONE });

interface FadeGeometry {
  fadeRight: number;
  viewportRight: number;
  gutter: number;
}

async function fadeGeometry(page: Page): Promise<FadeGeometry> {
  return page.evaluate(() => {
    const header = document.querySelector<HTMLElement>('.app-header')!;
    const box = header.getBoundingClientRect();
    const right = parseFloat(getComputedStyle(header, '::after').right);
    const gutter = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--scrollbar-gutter-width'));
    return { fadeRight: box.right - right, viewportRight: document.documentElement.clientWidth, gutter };
  });
}

async function openPhoneView(page: Page, view: 'threads' | 'content', menu?: string): Promise<void> {
  await page.addInitScript(({ v, m, app }) => {
    if (window.parent !== window) return;
    localStorage.setItem('lucidos-mobile-view', v);
    if (m) localStorage.setItem('lucidos-active-menu-item', m);
    if (app) localStorage.setItem('app-window-open', app);
  }, { v: view, m: menu ?? null, app: menu ? null : view === 'content' ? APP_ID : null });
  await gotoWithRetry(page, '/');
  await expect(page.locator(`.app-header[data-mobile-view="${view}"]`)).toBeVisible({ timeout: 15_000 });
  await page.waitForFunction(() => document.documentElement.style.getPropertyValue('--user-ui-scale') !== '', undefined, { timeout: 15_000 });
  await page.evaluate(() => new Promise<void>(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
}

test.describe('the phone header fade with classic scrollbars', () => {
  test.beforeAll(() => {
    fixture = createIframeAppFixture(APP_ID, {
      manifest: { id: APP_ID, name: 'Cream app', description: 'e2e fixture' },
      html: `<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><title>Cream app</title></head>
<body style="margin:0;height:100vh;background:#fff3c4"><div id="ready">ready</div></body>
</html>
`,
      js: '',
    });
    mkdirSync(resolve(WORKSPACE, 'data', NOTE_DIR), { recursive: true });
    const paragraphs = Array.from({ length: 80 }, (_, i) => `Paragraph ${i}.`).join('\n\n');
    writeFileSync(resolve(WORKSPACE, 'data', LONG_NOTE), `# Long note\n\n${paragraphs}\n`);
    writeFileSync(resolve(WORKSPACE, 'data', SHORT_NOTE), '# Short note\n\nOne line.\n');
  });

  test.afterAll(() => {
    fixture?.cleanup();
    rmSync(resolve(WORKSPACE, 'data', NOTE_DIR), { recursive: true, force: true });
  });

  test('reaches the right edge over a full-bleed app page', async ({ page }, info) => {
    await openPhoneView(page, 'content');
    const frame = page.frameLocator('iframe[data-role="app-ui-frame"]:visible');
    await expect(frame.locator('#ready')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('.app-ui-load-bar')).toHaveCount(0, { timeout: 15_000 });

    const geometry = await fadeGeometry(page);
    expect(geometry.gutter, 'this browser draws no classic scrollbar, so the case is moot').toBeGreaterThan(0);
    expect(geometry.fadeRight).toBe(geometry.viewportRight);
    await info.attach('app-view', { body: await page.screenshot(), contentType: 'image/png' });
  });

  test('stops at the gutter over the thread list, which reserves one', async ({ page }, info) => {
    await openPhoneView(page, 'threads');
    const list = page.locator('.thread-drawer-list:visible').first();
    await expect(list).toBeVisible({ timeout: 15_000 });

    const reserved = await list.evaluate(el => el.offsetWidth - el.clientWidth);
    const geometry = await fadeGeometry(page);
    expect(reserved).toBeGreaterThan(0);
    expect(geometry.fadeRight).toBe(geometry.viewportRight - reserved);
    await info.attach('threads-view', { body: await page.screenshot(), contentType: 'image/png' });
  });

  test('stops at the gutter over a column content view, which reserves one', async ({ page }) => {
    await openPhoneView(page, 'content', 'changes');
    const pane = page.locator('.mobile-swipe-pane .content-pane-body:visible').first();
    await expect(pane).toBeVisible({ timeout: 15_000 });

    const reserved = await pane.evaluate(el => el.offsetWidth - el.clientWidth);
    const geometry = await fadeGeometry(page);
    expect(reserved).toBeGreaterThan(0);
    expect(geometry.fadeRight).toBe(geometry.viewportRight - reserved);
  });

  for (const [note, lastLine, overflows] of [[LONG_NOTE, 'Paragraph 79', true], [SHORT_NOTE, 'One line.', false]] as const) {
    test(`stops at the reserved gutter over a ${overflows ? 'long' : 'short'} file preview`, async ({ page }) => {
      await openPhoneView(page, 'threads');
      await waitForEventStream(page);
      const res = await apiRequest(page).post('/api/v1/ui/navigate', {
        headers: { 'content-type': 'application/json' },
        data: { target: 'file', params: { file_path: note } },
      });
      expect(res.ok(), `POST /api/v1/ui/navigate file -> ${res.status()}`).toBeTruthy();
      await expect(page.locator('.content-pane-body .markdown-content:visible').first())
        .toContainText(lastLine, { timeout: 15_000 });

      const pane = page.locator('.mobile-swipe-pane .content-pane-body:visible').first();
      expect(await pane.evaluate(el => el.scrollHeight > el.clientHeight)).toBe(overflows);
      const reserved = await pane.evaluate(el => el.offsetWidth - el.clientWidth);
      const geometry = await fadeGeometry(page);
      expect(reserved).toBeGreaterThan(0);
      expect(geometry.fadeRight).toBe(geometry.viewportRight - reserved);
    });
  }
});
