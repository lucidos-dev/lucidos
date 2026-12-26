import { test, expect, Page } from './fixtures';
import {
  apiRequest, assertHealthy, disarmFollowSeed, ensureMobileView, navigateToApp, openSettingsView, uniqueMessage, waitForEventStream,
  waitForPaneAtRest, waitForVisibleInput, watchPreferenceReads,
} from './helpers';
import type { CodingAgentUpdateStatus } from '../src/api/client/settings';
import { randomUUID } from 'node:crypto';
import { cleanupCCThread, createCCThreadWithChange, ensureHomeThread, psql, seedThreadOfCounters, seedThreadRow } from './db-helpers';
import { showTouchGroups, TOUCH_GROUPS_ROOT } from './touch-area-groups';
import { probeTouchAreas, SMALL_ON_PURPOSE, TOUCH_ROW_PX } from './touch-area-probe';

const CODEX_UPDATE: CodingAgentUpdateStatus = {
  agent: 'codex', state: 'installed', source: 'managed', path: '/opt/codex',
  installed_version: '0.172.0', latest_version: '0.174.0', archive_size_bytes: 165_000_000,
  source_host: 'github.com', update_pending: true, skipped: false, provider_missing: false, last_error: null, check_error: null,
};

const SIZES = [{ width: 320, scale: 87.5 }, { width: 320, scale: 100 }, { width: 393, scale: 100 }, { width: 393, scale: 125 }] as const;

const PHONE = { width: 393, height: 852 };

const LISTS = ['triggers', 'changes', 'plugins', 'apps', 'app-store', 'files', 'notifications', 'new-trigger'] as const;
const SETTINGS = [
  'main', 'system-overview', 'thread-queue', 'prompt-footprint', 'backup', 'memory', 'disk-usage', 'environment-variables', 'debugging', 'developer',
  'communication-surfaces', 'appearance', 'keyboard-shortcuts', 'providers', 'models', 'intelligence', 'permissions',
  'mcp', 'coding-agents', 'accounts', 'locale', 'marketplaces', 'webhooks', 'devices', 'users', 'updates',
] as const;

async function openList(page: Page, target: string): Promise<void> {
  await waitForEventStream(page);
  const nav = await apiRequest(page).post('/api/v1/ui/navigate', {
    headers: { 'content-type': 'application/json' },
    data: { target },
  });
  expect(nav.ok(), `navigate to ${target} -> ${nav.status()}`).toBeTruthy();
}

async function hideToasts(page: Page): Promise<void> {
  await page.addStyleTag({ content: '.toast-container { display: none !important; }' });
}

async function expectFullTouchAreas(page: Page, where: string, root = '.content-pane-body'): Promise<void> {
  await waitForPaneAtRest(page);
  await expect(async () => {
    const report = await probeTouchAreas(page, root);
    expect(report.measured, `${where}: no control was measured`).toBeGreaterThan(0);
    expect(report.faults.map(f => `${f.control}: ${f.fault}`), where).toEqual([]);
  }).toPass({ timeout: 20_000, intervals: [250, 500, 1000] });
}

async function openApp(page: Page, scale = 100): Promise<void> {
  const preferencesSettled = watchPreferenceReads(page);
  await navigateToApp(page);
  await preferencesSettled();
  await setScale(page, scale);
  await hideToasts(page);
}

async function openThread(page: Page, threadId: string, scale: number): Promise<void> {
  await page.addInitScript((tid: string) => localStorage.setItem('lucidos-focused-thread', tid), threadId);
  await openApp(page, scale);
  await (await waitForVisibleInput(page)).fill('a draft');
  await expect(page.locator('.rung-control:visible[data-pending]')).toHaveCount(0);
}

async function setScale(page: Page, scale: number): Promise<void> {
  await page.evaluate((s) => document.documentElement.style.setProperty('--user-ui-scale', `${s}%`), scale);
  await expect
    .poll(() => page.evaluate(() => getComputedStyle(document.documentElement).fontSize), { timeout: 5_000 })
    .toBe(`${16 * scale / 100}px`);
}

async function openContent(page: Page, view: string, open: () => Promise<void>): Promise<void> {
  const title = () => page.evaluate(() => document.querySelector('.app-header .mobile-content-header')?.textContent ?? '');
  const before = await title();
  await open();
  await ensureMobileView(page, 'content');
  if (view !== 'main') {
    await expect.poll(title, { timeout: 5_000, message: `${view} never opened` }).not.toBe(before);
  }
}

test.beforeEach(async ({ page }) => {
  await assertHealthy(page);
});

test('every exclusion names a reason', () => {
  for (const { selector, reason } of SMALL_ON_PURPOSE) expect(reason, selector).not.toBe('');
});

for (const { width, scale } of SIZES) {
  test.describe(`Phone buttons take full-target taps at ${width} px and ${scale} %`, () => {
    test.use({ viewport: { width, height: 852 } });

    test('on the thread screen', async ({ page }) => {
      const suffix = uniqueMessage('touch').replace(/[^a-z0-9-]/g, '');
      const { threadId, changeId, branch, file } = createCCThreadWithChange('E2E Touch Thread', suffix);
      try {
        await openThread(page, threadId, scale);
        await expectFullTouchAreas(page, 'thread', '.mobile-swipe-pane .prompt-area');
      } finally {
        cleanupCCThread(threadId, changeId, branch, file);
      }
    });

    test('in groups of buttons that wrap, stack or sit close', async ({ page }) => {
      await openApp(page, scale);
      await showTouchGroups(page);
      await expectFullTouchAreas(page, 'button groups', TOUCH_GROUPS_ROOT);
    });

    test('in the route editor of a model', async ({ page }) => {
      await openApp(page, scale);
      await openContent(page, 'models', () => openSettingsView(page, 'models'));
      await page.getByRole('button', { name: 'Routes', exact: true }).first().click();
      const editor = page.locator('.model-routes-editor');
      const routes = editor.locator('.model-route-row');
      const before = await routes.count();
      await editor.getByRole('button', { name: 'Add route' }).click();
      await expect(routes).toHaveCount(before + 1);
      await expectFullTouchAreas(page, 'model route editor', '.model-routes-editor');
    });

    test('on the list screens', async ({ page }) => {
      const suffix = uniqueMessage('touch').replace(/[^a-z0-9-]/g, '');
      const { threadId, changeId, branch, file } = createCCThreadWithChange('E2E Touch Areas', suffix);
      try {
        await openApp(page, scale);
        for (const view of LISTS) {
          await test.step(view, async () => {
            await openContent(page, view, () => openList(page, view));
            await expectFullTouchAreas(page, view);
          });
        }
      } finally {
        cleanupCCThread(threadId, changeId, branch, file);
      }
    });

    test('on the settings pages', async ({ page }) => {
      test.setTimeout(240_000);
      await openApp(page, scale);
      for (const view of SETTINGS) {
        await test.step(view, async () => {
          await openContent(page, view, () => openSettingsView(page, view));
          await expectFullTouchAreas(page, `settings/${view}`);
        });
      }
    });
  });
}

test.describe('The header, the thread list and the menus', () => {
  test.use({ viewport: PHONE });

  test('take full-target taps', async ({ page }) => {
    const parent = randomUUID();
    const child = randomUUID();
    const now = new Date().toISOString();
    psql(seedThreadRow({ id: parent, title: 'E2E touch parent', totalChildren: 1, now, archiveState: 'inbox' }));
    psql(seedThreadRow({ id: child, title: 'E2E touch child', parentId: parent, now, archiveState: 'inbox' }));
    try {
      await openApp(page);

      await ensureMobileView(page, 'threads');
      await expect(page.locator('.family-disclosure:visible').first()).toBeVisible();
      await expectFullTouchAreas(page, 'thread list', '.thread-drawer');
      for (const view of ['threads', 'content', 'thread'] as const) {
        await ensureMobileView(page, view);
        await expectFullTouchAreas(page, `header of ${view}`, `.app-header .mobile-${view}-header`);
      }
      for (const list of ['files', 'apps', 'triggers'] as const) {
        await openList(page, list);
        await ensureMobileView(page, 'content');
        await expect(page.locator('.mobile-content-title')).toHaveText(new RegExp(list, 'i'));
        await expectFullTouchAreas(page, `header of ${list}`, '.app-header .mobile-content-header');
      }
      await page.evaluate((id) => { location.hash = `#thread=${id}`; }, parent);
      await ensureMobileView(page, 'thread');

      for (const opener of ['.hamburger-panel', '.brand-mark', '.thread-title-menu']) {
        await page.locator(`${opener}:visible`).first().click();
        await expect(page.locator('[data-overlay-panel]:visible').first()).toBeVisible();
        await expectFullTouchAreas(page, `menu of ${opener}`, '[data-overlay-panel]');
        await page.keyboard.press('Escape');
        await expect(page.locator('[data-overlay-panel]:visible')).toHaveCount(0);
      }
    } finally {
      cleanupCCThread(child);
      cleanupCCThread(parent);
    }
  });
});

test.describe('Rows and buttons that show only after a tap', () => {
  test.use({ viewport: PHONE });

  test('dropdown choices are full rows', async ({ page }) => {
    await openApp(page);
    await openContent(page, 'locale', () => openSettingsView(page, 'locale'));
    await page.locator('.content-pane-body .dropdown-trigger:visible').first().click();
    await expect(page.locator('.dropdown-option:visible').first()).toBeVisible();
    await expectFullTouchAreas(page, 'open dropdown', 'body');
    const heights = await page.locator('.dropdown-option:visible').evaluateAll(all => all.map(e => e.getBoundingClientRect().height));
    expect(Math.min(...heights)).toBeGreaterThanOrEqual(TOUCH_ROW_PX - 0.5);
  });

  test('thread filter choices are full rows', async ({ page }) => {
    await openApp(page);
    await ensureMobileView(page, 'threads');
    await page.locator('.filter-btn:visible').click();
    const choices = page.locator('.thread-filter-option:visible');
    await expect(choices.first()).toBeVisible();
    await expectFullTouchAreas(page, 'thread filter', '.thread-filter-panel');
    const heights = await choices.evaluateAll(all => all.map(e => e.getBoundingClientRect().height));
    expect(Math.min(...heights)).toBeGreaterThanOrEqual(TOUCH_ROW_PX - 0.5);
  });

  test('the workspace picker', async ({ page }) => {
    const workspace = (id: string, health: string) => ({ id, name: id, port: 1, health, autostart: true });
    let workspaces = [workspace('dev', 'healthy'), workspace('myws', 'unhealthy')];
    await page.route('**/~/**', async (route) => {
      const url = new URL(route.request().url());
      const path = url.pathname.replace(/^\/~/, '');
      if (path === '/api/v1/auth/session') return route.fulfill({ json: { paired: true } });
      if (path === '/api/v1/control/workspaces') {
        return route.fulfill({ json: { workspaces, order: [] } });
      }
      if (path.startsWith('/api/')) return route.fulfill({ status: 404, json: {} });
      const served = await route.fetch({ url: `${url.origin}${path}` });
      if (path !== '/') return route.fulfill({ response: served });
      return route.fulfill({ response: served, body: (await served.text()).replace(/<base [^>]*>/, '').replace('<head>', '<head><base href="/~/">') });
    });
    await page.goto('/~/?pick=1');
    const create = page.getByRole('button', { name: '+ New workspace' });
    await expect(create).toBeVisible();
    await expectFullTouchAreas(page, 'workspace picker', 'body');

    await page.getByRole('button', { name: 'More actions for dev' }).click();
    await expect(page.locator('.ws-picker-menu-item:visible').first()).toBeVisible();
    await expectFullTouchAreas(page, 'workspace row menu', '.ws-picker-menu');
    await page.keyboard.press('Escape');
    await expect(page.locator('.ws-picker-menu-item:visible')).toHaveCount(0);

    await create.click();
    await expect(page.getByPlaceholder('Workspace name')).toBeVisible();
    await expectFullTouchAreas(page, 'new workspace form', 'body');

    workspaces = [];
    await page.reload();
    await expect(page.locator('.ws-picker-suggestion').first()).toBeVisible();
    await expectFullTouchAreas(page, 'first workspace form', 'body');
  });
});

test.describe('The buttons that float over the conversation', () => {
  test.use({ viewport: PHONE });

  for (const scale of [75, 100, 125]) {
    test(`are drawn as big as Send at ${scale} %`, async ({ page }) => {
      const threadId = seedThreadOfCounters({ turns: 5, stepsPerTurn: 14, title: 'E2E floating buttons' });
      try {
        await disarmFollowSeed(page);
        await openThread(page, threadId, scale);
        await page.evaluate(() => {
          const el = document.querySelector('.mobile-swipe-pane .thread-content') as HTMLElement;
          el.scrollTop = (el.scrollHeight - el.clientHeight) / 2;
        });
        for (const button of ['.scroll-to-top.visible', '.scroll-to-bottom.visible', '.follow-toggle']) {
          await expect(page.locator(`.mobile-swipe-pane ${button}`)).toHaveCount(1);
          const box = await page.locator(`.mobile-swipe-pane ${button}`).boundingBox();
          expect(box!.width, button).toBeCloseTo(36 * scale / 100, 0);
        }
        await expectFullTouchAreas(page, 'thread with floating buttons', '.mobile-swipe-pane .thread-pane');
      } finally {
        psql(`DELETE FROM events WHERE thread_id = '${threadId}'; DELETE FROM thread_summaries WHERE thread_id = '${threadId}'`);
      }
    });
  }
});

test.describe('A header with every icon on show', () => {
  for (const { width, home } of [{ width: 320, home: true }, { width: 320, home: false }, { width: 393, home: true }]) {
    test(`keeps them apart at ${width} px, ${home ? 'with' : 'without'} Home`, async ({ page }) => {
      if (home) ensureHomeThread();
      else psql('DELETE FROM thread_summaries WHERE is_home');
      await page.setViewportSize({ width, height: 852 });
      await page.route('**/api/v1/coding-agents/updates', (route) => route.fulfill({ json: [CODEX_UPDATE] }));
      await openApp(page);

      await ensureMobileView(page, 'thread');
      await expect(page.locator('.mobile-thread-header .home-thread-btn:visible')).toHaveCount(home ? 1 : 0);
      await expect(page.locator('.mobile-thread-header .coding-agent-updates-trigger')).toBeVisible();
      await expectFullTouchAreas(page, 'thread header with updates', '.app-header .mobile-thread-header');

      await openList(page, 'files');
      await ensureMobileView(page, 'content');
      const edges = await page.evaluate(() => {
        const box = (selector: string) => document.querySelector(`.mobile-content-header ${selector}`)!.getBoundingClientRect();
        return { indicator: box('.mobile-refresh-indicator').right, back: box('.content-back-btn').left };
      });
      expect(edges.indicator, 'the refresh indicator is drawn over Back').toBeLessThanOrEqual(edges.back + 0.5);
    });
  }
});

test.describe('The desktop layout keeps its touch areas on a touch screen', () => {
  test.use({ viewport: { width: 1280, height: 800 } });

  test('a toggle and a segmented button reach no further than they are drawn', async ({ page }) => {
    await navigateToApp(page);
    await openSettingsView(page, 'appearance');
    await expect(page.locator('.segmented-btn:visible').first()).toBeVisible();
    const reading = await page.evaluate(() => {
      const probe = document.createElement('div');
      probe.style.cssText = 'position:absolute;width:var(--icon-tap-target)';
      document.body.append(probe);
      const target = probe.getBoundingClientRect().width / parseFloat(getComputedStyle(document.documentElement).fontSize);
      probe.remove();
      const reach = (selector: string) => getComputedStyle(document.querySelector(selector)!, '::before').content;
      return { target, segmented: reach('.segmented-btn'), toggle: reach('.toggle-switch') };
    });
    expect(reading).toEqual({ target: 2.25, segmented: 'none', toggle: 'none' });
  });
});

test.describe('A phone-wide window with a mouse', () => {
  test.use({ viewport: PHONE, isMobile: false, hasTouch: false });

  test('gets the same areas', async ({ page }) => {
    await openApp(page);
    await openContent(page, 'appearance', () => openSettingsView(page, 'appearance'));
    await expectFullTouchAreas(page, 'settings/appearance with a mouse');
  });
});
