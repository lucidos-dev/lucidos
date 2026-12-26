import { chromium, devices, webkit } from '@playwright/test';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

export const PROJECTS = {
  'desktop-chromium': { engine: chromium, options: { viewport: { width: 1280, height: 800 } } },
  'phone-chromium': { engine: chromium, options: devices['iPhone 13'] },
  'phone-webkit': { engine: webkit, options: devices['iPhone 13'] },
};

export const EXPECTATIONS = {
  'pair-desktop': page => [page.getByRole('heading', { name: 'Pair this device' })],
  'pair-phone': page => [
    page.getByRole('heading', { name: 'Install Lucidos first' }),
    page.getByRole('button', { name: 'Pair this browser instead' }),
  ],
  picker: page => [page.getByRole('button', { name: '+ New workspace' })],
};

const RETRY_TEXT = 'Tap to retry';

export async function openContext(browser, project, origin, overrides = {}) {
  const context = await browser.newContext({
    ...PROJECTS[project].options,
    ignoreHTTPSErrors: true,
    serviceWorkers: 'block',
    reducedMotion: 'reduce',
    ...overrides,
  });
  const traffic = { offOrigin: [], responses: [] };
  await context.route('**/*', route => {
    const url = route.request().url();
    if (url.startsWith('data:') || url.startsWith('blob:') || new URL(url).origin === origin) {
      return route.continue();
    }
    traffic.offOrigin.push(url);
    return route.abort('blockedbyclient');
  });
  context.on('response', response => {
    const request = response.request();
    const url = new URL(response.url());
    if (url.origin !== origin) return;
    traffic.responses.push({
      method: request.method(),
      path: url.pathname,
      query: url.search,
      status: response.status(),
      type: request.resourceType(),
      bootSplash: Boolean(response.headers()['x-lucidos-boot-splash']),
    });
  });
  return { context, traffic };
}

async function referencedUrls(page) {
  return page.evaluate(() => {
    const urls = new Set();
    for (const el of document.querySelectorAll('link[href], script[src], img[src]')) {
      const value = el.getAttribute('href') ?? el.getAttribute('src');
      if (!value || value.startsWith('data:') || value.startsWith('blob:')) continue;
      urls.add(new URL(value, document.baseURI).href);
    }
    const manifest = document.querySelector('link[rel="manifest"]');
    return {
      urls: [...urls],
      manifestHref: manifest?.href ?? null,
      staticManifest: new URL('manifest.json', document.baseURI).href,
    };
  });
}

async function fetchStatus(context, url) {
  const response = await context.request.get(url, { failOnStatusCode: false, maxRedirects: 0 });
  const body = response.status() >= 400 ? (await response.text()).slice(0, 120) : '';
  const html = (response.headers()['content-type'] ?? '').startsWith('text/html');
  return { status: response.status(), body, html, json: response.ok() ? await response.json().catch(() => null) : null };
}

function assetProblem(result) {
  if (result.status !== 200) return `answered ${result.status} ${result.body}`.trim();
  return result.html ? 'answered the HTML entry' : null;
}

async function checkManifest(context, origin, references, failures) {
  const sources = [references.staticManifest];
  let inline = null;
  if (references.manifestHref?.startsWith('data:')) {
    inline = JSON.parse(decodeURIComponent(references.manifestHref.slice(references.manifestHref.indexOf(',') + 1)));
  } else if (references.manifestHref) {
    sources.push(references.manifestHref);
  }
  const manifests = inline ? [inline] : [];
  for (const url of new Set(sources)) {
    const result = await fetchStatus(context, url);
    if (result.status !== 200 || !result.json) {
      failures.push(`manifest ${new URL(url).pathname} answered ${result.status} ${result.body}`.trim());
    } else {
      manifests.push(result.json);
    }
  }
  if (manifests.length === 0 && references.manifestHref === null) failures.push('document names no manifest');
  for (const manifest of manifests) {
    for (const icon of manifest.icons ?? []) {
      const url = new URL(icon.src, `${origin}/~/`).href;
      if (new URL(url).origin !== origin) continue;
      const problem = assetProblem(await fetchStatus(context, url));
      if (problem) failures.push(`manifest icon ${new URL(url).pathname} ${problem}`);
    }
  }
}

export async function checkUsableUi(page, { origin, expect, path = '/~/', timeoutMs = 20_000 }) {
  const context = page.context();
  const failures = [];
  const pageErrors = [];
  page.on('pageerror', error => pageErrors.push(error.message));
  const started = Date.now();
  const document = await page.goto(`${origin}${path}`, { waitUntil: 'domcontentloaded' });
  const documentMs = Date.now() - started;
  if (document?.status() !== 200) failures.push(`document ${path} answered ${document?.status()}`);
  const controls = EXPECTATIONS[expect](page);
  let readyMs = null;
  try {
    for (const control of controls) await control.waitFor({ state: 'visible', timeout: timeoutMs });
    readyMs = Date.now() - started;
  } catch {
    failures.push(`expected ${expect} controls never rendered`);
  }
  await page.waitForLoadState('networkidle', { timeout: 5_000 }).catch(() => {});
  if (await page.getByText(RETRY_TEXT).isVisible().catch(() => false)) failures.push(`page shows "${RETRY_TEXT}"`);
  const references = await referencedUrls(page);
  for (const url of references.urls) {
    if (new URL(url).origin !== origin) continue;
    const problem = assetProblem(await fetchStatus(context, url));
    if (problem) failures.push(`referenced ${new URL(url).pathname} ${problem}`);
  }
  await checkManifest(context, origin, references, failures);
  return { ok: failures.length === 0, failures, pageErrors, documentMs, readyMs, referenced: references.urls.length };
}

const INTENDED_REFUSALS = new Set([
  '/~/api/v1/control/gateway/check-updates',
  '/~/api/v1/remote-gateways',
  '/~/api/v1/auth/gateways',
  '/~/api/v1/control/tailnet-status',
  '/~/api/v1/control/network-config',
  '/~/api/v1/control/tls',
  '/~/api/v1/control/external-address',
]);

function isIntendedRefusal(response) {
  return response.status === 403 && INTENDED_REFUSALS.has(response.path);
}

export function refusedResponses(traffic, allowStatus = () => false) {
  return traffic.responses.filter(r => r.status >= 400 && !isIntendedRefusal(r) && !allowStatus(r));
}

async function main() {
  const args = Object.fromEntries(process.argv.slice(2).map(arg => arg.replace(/^--/, '').split('=')));
  const { origin, project, expect, out } = args;
  if (!origin || !PROJECTS[project] || !EXPECTATIONS[expect] || !out) {
    throw new Error('usage: usable-ui.mjs --origin=URL --project=desktop-chromium|phone-chromium|phone-webkit --expect=pair-desktop|pair-phone|picker --out=DIR');
  }
  await mkdir(out, { recursive: true });
  const browser = await PROJECTS[project].engine.launch({ headless: true });
  try {
    const { context, traffic } = await openContext(browser, project, origin);
    const page = await context.newPage();
    const result = await checkUsableUi(page, { origin, expect });
    const refused = refusedResponses(traffic);
    for (const r of refused) result.failures.push(`${r.type} ${r.method} ${r.path} answered ${r.status}`);
    result.ok = result.failures.length === 0;
    result.refused = refused;
    result.offOrigin = traffic.offOrigin;
    result.screenshot = join(out, `${project}-${expect}.png`);
    await page.screenshot({ path: result.screenshot });
    console.log(JSON.stringify(result, null, 2));
    process.exitCode = result.ok ? 0 : 1;
  } finally {
    await browser.close();
  }
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) await main();
