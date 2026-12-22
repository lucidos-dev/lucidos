import { test, expect } from './fixtures';
import { openFilesPanel, patchBootstrap, tapEventStream, waitForEventStream, waitForWorkspaceReady } from './helpers';

const API_PREFIX = '/api/v1';
const INITIAL_SHELL_ROUTES = new Set(['/health', '/bootstrap', '/threads', '/data']);
const SLICE_ROUTES = new Set([
  '/preferences', '/notifications', '/users/me', '/users', '/pinned-apps', '/apps', '/models',
  '/intelligence-ladder', '/models/spend-cap-holds', '/backup/last-successful', '/release-notices',
  '/memory/embedding-model-status', '/webhooks/ingress', '/webhooks/refusals', '/plugins/installed',
  '/plugins/catalog', '/triggers', '/triggers/historical', '/trigger-groups', '/thread-queue',
  '/repositories', '/threads/filter-facets', '/devices', '/changes', '/engine/version-status',
]);

function isSliceRead(value: string): boolean {
  const url = new URL(value);
  const path = url.pathname.slice(API_PREFIX.length);
  if (path === '/notifications') return url.searchParams.get('filter') === 'unread';
  if (path === '/intelligence-ladder') return url.searchParams.get('surface') === 'chat';
  return SLICE_ROUTES.has(path);
}

test('cold start and Lagged repair skip narrow slice and workspace file reads', async ({ page }, info) => {
  await tapEventStream(page, [
    'NotificationCreated', 'EngineVersionStatusChanged', 'EngineBuildStateChanged',
    'FrontendRefreshStateChanged', 'PluginCatalogScanned', 'DeviceRegistered',
  ]);
  await page.addInitScript(() => {
    localStorage.setItem('lucidos-active-menu-item', 'apps');
    const originalFetch = window.fetch;
    const reads: Array<{ path: string; start: number; status?: number }> = [];
    Object.assign(window, { bootstrapTestReads: reads });
    window.fetch = (input, init) => {
      const url = new URL(input instanceof Request ? input.url : input.toString(), location.href);
      if ((init?.method ?? (input instanceof Request ? input.method : 'GET')).toUpperCase() !== 'GET' ||
          url.origin !== location.origin || !url.pathname.startsWith('/api/v1/')) return originalFetch(input, init);
      const read: (typeof reads)[number] = { path: url.pathname, start: performance.now() };
      reads.push(read);
      const response = originalFetch(input, init);
      if (url.pathname === '/api/v1/bootstrap') {
        void response.then(result => { read.status = result.status; }, () => { read.status = 0; });
      }
      return response;
    };
    const stream = new MutationObserver(() => {
      if (document.documentElement?.dataset.lucidosEventStream !== 'connected') return;
      performance.mark('test:firstStreamOpen');
      stream.disconnect();
    });
    stream.observe(document, { subtree: true, attributes: true, attributeFilter: ['data-lucidos-event-stream'] });
  });

  const reads: string[] = [];
  page.on('request', request => {
    if (request.method() === 'GET' && new URL(request.url()).pathname.startsWith(`${API_PREFIX}/`)) {
      reads.push(request.url());
    }
  });
  const bootstrapStatuses = () => page.evaluate(() => {
    const { bootstrapTestReads } = window as unknown as { bootstrapTestReads: Array<{ status?: number }> };
    return bootstrapTestReads.flatMap(({ status }) => status === undefined ? [] : [status]);
  });
  await page.goto('/');
  await waitForEventStream(page);
  await waitForWorkspaceReady(page);
  await page.waitForFunction(() => performance.getEntriesByName('lucidos:boot:threadsLoaded').length === 1);
  await expect.poll(bootstrapStatuses).toEqual([200]);

  const coldStart = await page.evaluate(() => {
    const { bootstrapTestReads } = window as unknown as { bootstrapTestReads: Array<{ path: string; start: number }> };
    const firstOpen = performance.getEntriesByName('test:firstStreamOpen')[0].startTime;
    const firstPaint = performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? null;
    return {
      beforeOpen: bootstrapTestReads.filter(read => read.start < firstOpen).map(read => read.path),
      beforeFirstContentfulPaint: firstPaint === null ? null : bootstrapTestReads.filter(read => read.start < firstPaint).map(read => read.path),
    };
  });
  const beforeOpenShell = coldStart.beforeOpen.filter(path => INITIAL_SHELL_ROUTES.has(path.slice(API_PREFIX.length)));
  const metrics = {
    ...coldStart,
    beforeOpenShell,
    coldStartGets: reads.map(value => new URL(value).pathname),
    bootstrapStatuses: await bootstrapStatuses(),
  };
  await info.attach('bootstrap cold-start request counts', { body: JSON.stringify(metrics, null, 2), contentType: 'application/json' });
  console.log(`bootstrap cold start: ${JSON.stringify(metrics)}`);
  expect(beforeOpenShell).toContain(`${API_PREFIX}/health`);
  expect(beforeOpenShell.length).toBeLessThan(5);
  expect(reads.filter(isSliceRead)).toEqual([]);

  const badge = page.locator('.brand-unread-badge:visible').first();
  await expect(badge).toHaveCount(0);
  await patchBootstrap(page, snapshot => {
    snapshot.unread_notifications = { data: {
      notifications: [{
        id: 'gap-notification', title: 'Missed while offline', message: 'Recovered from the snapshot',
        created_at: '2026-01-01T00:00:00Z', read: false,
      }],
      unread_count: 1, has_more: false,
    } };
  });

  const gapStart = reads.length;
  await page.evaluate(() => window.deliverStreamFrame?.({ type: 'Lagged', data: { count: 12 } }));
  await expect(badge).toHaveText('1');
  await waitForEventStream(page);
  await expect.poll(() => reads.slice(gapStart).filter(value => new URL(value).pathname === `${API_PREFIX}/threads`).length).toBe(1);
  await expect.poll(bootstrapStatuses).toEqual([...metrics.bootstrapStatuses, 200]);
  expect(reads.slice(gapStart).filter(isSliceRead)).toEqual([]);
  const fileReads = () => reads.filter(value => new URL(value).pathname === `${API_PREFIX}/data`);
  expect(fileReads()).toEqual([]);

  await page.route(url => url.pathname === `${API_PREFIX}/data`, route =>
    route.fulfill({ json: ['artifacts/boot-listing-probe.md'] }));
  await page.keyboard.press('ControlOrMeta+p');
  const search = page.locator('[data-role="file-search-input"]');
  await expect(search).toBeVisible();
  await search.fill('boot-listing-probe');
  await expect(page.getByRole('button', { name: /boot-listing-probe\.md/ })).toBeVisible();
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Open menu' }).click();
  await openFilesPanel(page);
  await expect(page.locator('.workspace-files-view').getByText('boot-listing-probe.md')).toBeVisible();
  expect(fileReads()).toHaveLength(1);
});
