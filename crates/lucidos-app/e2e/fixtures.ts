import { test as base, request as pwRequest } from '@playwright/test';
import type { APIRequestContext, BrowserContext, Page as PlaywrightPage } from '@playwright/test';
import { coverageDir, recordCoverage, type CoverageRecorder } from './coverage';
import { HARNESS_DEVICE_ID, registerHarnessDevice } from './harnessDevice';
import { stampPageRequests, withDeviceStamp } from './harnessStamp';
import { TAB_WINDOW_ID_KEY } from '../src/utils/windowIdKey';

export { expect } from '@playwright/test';
export type { APIRequestContext, Locator, Page } from '@playwright/test';

type NewContextOptions = Parameters<typeof pwRequest.newContext>[0];

async function newIdentifiedContext(options?: NewContextOptions): Promise<APIRequestContext> {
  const ctx = await pwRequest.newContext({
    ignoreHTTPSErrors: true,
    ...options,
    extraHTTPHeaders: {
      'x-lucidos-device-id': HARNESS_DEVICE_ID,
      ...options?.extraHTTPHeaders,
    },
  });
  await registerHarnessDevice(ctx);
  return stampedRequests(ctx, HARNESS_DEVICE_ID);
}

const REQUEST_METHODS = new Set(['get', 'post', 'put', 'patch', 'delete', 'head', 'fetch']);

function stampedRequests(ctx: APIRequestContext, deviceId: string): APIRequestContext {
  return new Proxy(ctx, {
    get(target, prop) {
      const value: unknown = Reflect.get(target, prop, target);
      if (typeof value !== 'function') return value;
      if (typeof prop !== 'string' || !REQUEST_METHODS.has(prop)) return value.bind(target);
      return (url: unknown, options?: { headers?: Record<string, string> }) =>
        value.call(target, url, {
          ...options,
          headers: withDeviceStamp({ 'x-lucidos-device-id': deviceId, ...options?.headers }),
        });
    },
  });
}

export const request = { newContext: newIdentifiedContext };

const WEBKIT_CONTEXT_PREFLIGHT_ATTEMPTS = 3;
const WEBKIT_CONTEXT_PREFLIGHT_TIMEOUT_MS = 10_000;
const WEBKIT_CONTEXT_CLOSE_GRACE_MS = 1_000;
const WEBKIT_CONTEXT_PREFLIGHT_PATH = '/api/v1/health';

type ContextFactory = () => Promise<{
  context: BrowserContext;
  close: () => Promise<void>;
}>;

async function closeWithGrace(close: () => Promise<void>): Promise<boolean> {
  const closePromise = close().catch(() => {
  });
  const timeoutPromise = new Promise<'timeout'>((resolve) => {
    setTimeout(() => resolve('timeout'), WEBKIT_CONTEXT_CLOSE_GRACE_MS);
  });

  return (await Promise.race([closePromise.then(() => 'closed' as const), timeoutPromise])) === 'closed';
}

async function closePageQuietly(page: PlaywrightPage): Promise<void> {
  await closeWithGrace(() => page.close());
}

async function preflightWebKitContext(context: BrowserContext, baseURL: string | undefined): Promise<void> {
  if (!baseURL) throw new Error('WebKit context preflight requires Playwright baseURL');

  const page = await context.newPage();
  try {
    const url = new URL(WEBKIT_CONTEXT_PREFLIGHT_PATH, baseURL).toString();
    await page.goto(url, { waitUntil: 'commit', timeout: WEBKIT_CONTEXT_PREFLIGHT_TIMEOUT_MS });
  } finally {
    await closePageQuietly(page);
  }
}

const coverageRecorders = new WeakMap<BrowserContext, CoverageRecorder>();

export const CODING_AGENT_UPDATES_URL = '**/api/v1/coding-agents/updates';

export function withoutHostUpdates<T extends { update_pending: boolean }>(rows: T[]): T[] {
  return rows.map((row) => ({ ...row, update_pending: false }));
}

export const KEEP_WINDOW_ONCE_KEY = 'lucidos-e2e-keep-window-once';

export const test = base.extend({
  request: async ({ baseURL }, use) => {
    const ctx = await newIdentifiedContext({ baseURL });
    try {
      await use(ctx);
    } finally {
      await ctx.dispose();
    }
  },
  context: async ({ browserName, baseURL, _contextFactory }, use, testInfo) => {
    const createContext = _contextFactory as ContextFactory;
    if (browserName !== 'webkit') {
      const ready = await createContext();
      await stampPageRequests(ready.context);
      const dir = coverageDir();
      const recorder = dir && browserName === 'chromium' ? recordCoverage(ready.context, dir) : undefined;
      if (recorder) coverageRecorders.set(ready.context, recorder);
      try {
        await use(ready.context);
      } finally {
        await recorder?.flush(testInfo);
        await ready.close();
      }
      return;
    }

    let ready: Awaited<ReturnType<ContextFactory>> | undefined;
    let lastErr: unknown;
    for (let attempt = 1; attempt <= WEBKIT_CONTEXT_PREFLIGHT_ATTEMPTS; attempt += 1) {
      const candidate = await createContext();
      try {
        await preflightWebKitContext(candidate.context, baseURL);
        ready = candidate;
        break;
      } catch (err) {
        lastErr = err;
        const closed = await closeWithGrace(candidate.close);
        if (attempt < WEBKIT_CONTEXT_PREFLIGHT_ATTEMPTS) {
          console.warn(
            `[webkit context preflight] discarded context after failed localhost commit (${attempt}/${WEBKIT_CONTEXT_PREFLIGHT_ATTEMPTS})`,
          );
          if (!closed) {
            console.warn('[webkit context preflight] failed context close still pending; trying a fresh context');
          }
        }
      }
    }

    if (!ready) throw lastErr;
    await stampPageRequests(ready.context);

    try {
      await use(ready.context);
    } finally {
      await ready.close();
    }
  },
  page: async ({ page, context }, use) => {
    await page.addInitScript(([idKey, keepKey]: string[]) => {
      if (window.parent !== window) return;
      try {
        if (sessionStorage.getItem(keepKey) !== null) {
          sessionStorage.removeItem(keepKey);
          return;
        }
        for (let i = sessionStorage.length - 1; i >= 0; i--) {
          const key = sessionStorage.key(i);
          if (key?.endsWith(idKey)) sessionStorage.removeItem(key);
        }
      } catch {  }
    }, [TAB_WINDOW_ID_KEY, KEEP_WINDOW_ONCE_KEY]);
    await page.route(CODING_AGENT_UPDATES_URL, async (route) => {
      const response = await route.fetch({ headers: withDeviceStamp(route.request().headers()) }).catch(() => null);
      if (response === null) return route.abort();
      if (!response.ok()) return route.fulfill({ response });
      return route.fulfill({ response, json: withoutHostUpdates(await response.json()) });
    });
    await coverageRecorders.get(context)?.started(page);
    try {
      await use(page);
    } finally {
      if (!page.isClosed()) await page.unrouteAll({ behavior: 'ignoreErrors' });
    }
  },
});
