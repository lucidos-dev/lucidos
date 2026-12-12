import type { Frame } from '@playwright/test';
import { test, expect } from './fixtures';
import { appPath, createIframeAppFixture } from './db-helpers';
import { gotoStandaloneApp, isMobileViewport } from './helpers';

const LONG_PRESS_WAIT_MS = 700;

const AUTO_CLEAR_WAIT_MS = 4000;

async function touch(
  app: Frame,
  selector: string,
  type: 'touchstart' | 'touchmove' | 'touchend',
  dx = 0,
): Promise<void> {
  await app.evaluate(({ sel, kind, offset }) => {
    const el = document.querySelector<HTMLElement>(sel);
    if (!el) throw new Error(`no element for ${sel}`);
    const r = el.getBoundingClientRect();
    const x = r.left + r.width / 2 + offset;
    const y = r.top + r.height / 2;
    const ev = new Event(kind, { bubbles: true, cancelable: true, composed: true });
    const point = { identifier: 1, target: el, clientX: x, clientY: y, pageX: x, pageY: y };
    const list = kind === 'touchend' ? [] : [point];
    Object.defineProperty(ev, 'touches', { value: list });
    Object.defineProperty(ev, 'targetTouches', { value: list });
    Object.defineProperty(ev, 'changedTouches', { value: [point] });
    el.dispatchEvent(ev);
  }, { sel: selector, kind: type, offset: dx });
}

async function longPress(app: Frame, selector: string): Promise<void> {
  await touch(app, selector, 'touchstart');
  await app.waitForTimeout(LONG_PRESS_WAIT_MS);
}

async function longPressThenClick(app: Frame, selector: string): Promise<boolean> {
  await app.evaluate((sel) => {
    const el = document.querySelector<HTMLElement>(sel);
    if (!el) throw new Error(`no element for ${sel}`);
    const w = window as unknown as { __clicked: boolean };
    w.__clicked = false;
    el.addEventListener('click', () => { w.__clicked = true; });
  }, selector);

  await longPress(app, selector);
  await touch(app, selector, 'touchend');
  await app.evaluate((sel) => document.querySelector<HTMLElement>(sel)?.click(), selector);
  return app.evaluate(() => (window as unknown as { __clicked: boolean }).__clicked);
}

async function tooltipOwners(app: Frame): Promise<(string | null)[]> {
  return app.evaluate(() =>
    Array.from(document.querySelectorAll('#tooltip')).map((el) => el.getAttribute('data-owner')));
}

async function measure(app: Frame, selector: string) {
  return app.evaluate((sel) => {
    const tip = document.querySelector<HTMLElement>('#tooltip');
    const arrow = document.querySelector<HTMLElement>('#tooltip-arrow');
    const el = document.querySelector<HTMLElement>(sel);
    if (!tip || !arrow || !el) throw new Error('tooltip or target missing');
    const t = tip.getBoundingClientRect();
    const a = arrow.getBoundingClientRect();
    const e = el.getBoundingClientRect();
    return {
      above: tip.classList.contains('above'),
      tipLeft: t.left,
      tipRight: t.right,
      tipTop: t.top,
      tipBottom: t.bottom,
      arrowCentre: a.left + a.width / 2,
      targetCentre: e.left + e.width / 2,
      targetTop: e.top,
      targetBottom: e.bottom,
      viewportWidth: window.innerWidth,
    };
  }, selector);
}

const PROBE_STYLE = `
  body { margin: 0; }
  .probe { position: fixed; width: 4rem; height: 2rem; }
  #near-top { top: 0; left: 140px; }
  #mid { top: 300px; left: 140px; }
  #left-edge { top: 380px; left: 0; width: 20px; }
  #right-edge { top: 380px; right: 0; width: 20px; }
`;

const APP_ID = 'e2e-sdk-tooltip-test';
let fixture: { cleanup: () => void };

test.describe('SDK iframe tooltip', () => {
  test.beforeAll(() => {
    fixture = createIframeAppFixture(APP_ID, {
      html: `<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8">
<title>SDK tooltip test</title>
<link rel="stylesheet" href="/api/v1/sdk-iframe.css">
<script src="/api/v1/sdk.js"></script>
<style>${PROBE_STYLE}</style>
</head>
<body>
<button class="probe" id="near-top" data-tooltip="No room above this one">Top</button>
<button class="probe" id="mid" data-tooltip="Hello from the SDK" data-tooltip-title="Shared tooltip">Middle</button>
<button class="probe" id="left-edge" data-tooltip="Stays inside the viewport">L</button>
<button class="probe" id="right-edge" data-tooltip="Stays inside the viewport">R</button>
<div id="status">init</div>
<script src="script.js"></script>
</body>
</html>
`,
      js: `document.querySelector('#status').textContent = 'ready';`,
    });
  });

  test.afterAll(() => {
    fixture.cleanup();
  });

  test('a hover reveals the tooltip above the element, and mouseout hides it', async ({ page }) => {
    test.skip(isMobileViewport(page), 'Pointer hover only. The touch cases below cover mobile.');
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await app.evaluate(() => {
      (window as unknown as { __tipDelay: Promise<number> }).__tipDelay = new Promise<number>((resolve) => {
        document.addEventListener('mouseover', function first() {
          document.removeEventListener('mouseover', first, true);
          const t0 = performance.now();
          const poll = setInterval(() => {
            const tip = document.querySelector<HTMLElement>('#tooltip');
            if (tip && tip.style.opacity === '1') {
              clearInterval(poll);
              resolve(performance.now() - t0);
            }
          }, 10);
          setTimeout(() => { clearInterval(poll); resolve(-1); }, 5000);
        }, true);
      });
    });

    await app.hover('#mid');
    const tooltip = app.locator('#tooltip');
    await expect(tooltip).toBeVisible({ timeout: 5000 });

    const delayMs = await app.evaluate(() => (window as unknown as { __tipDelay: Promise<number> }).__tipDelay);
    expect(delayMs, 'the layer waits out its hover delay before showing').toBeGreaterThan(200);

    await expect(app.locator('#tooltip-title')).toHaveText('Shared tooltip');
    await expect(app.locator('#tooltip-text')).toHaveText('Hello from the SDK');

    const geom = await measure(app, '#mid');
    expect(geom.above, 'above by default, when there is room').toBe(true);
    expect(geom.tipBottom).toBeLessThanOrEqual(geom.targetTop);
    expect(Math.abs(geom.arrowCentre - geom.targetCentre)).toBeLessThan(2);

    await page.mouse.move(5, 5);
    await expect(tooltip).toBeHidden();
  });

  test('with no room above, the tooltip flips below', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await longPress(app, '#near-top');
    await expect(app.locator('#tooltip')).toBeVisible();

    const geom = await measure(app, '#near-top');
    expect(geom.above, 'the flip drops the .above class, which flips the arrow').toBe(false);
    expect(geom.tipTop).toBeGreaterThanOrEqual(geom.targetBottom);
  });

  test('a tooltip wider than its anchor is clamped inside the viewport', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await longPress(app, '#left-edge');
    await expect(app.locator('#tooltip')).toBeVisible();
    const left = await measure(app, '#left-edge');
    expect(left.tipLeft, 'centring on a left-edge anchor would run off screen').toBeLessThan(9.5);
    expect(left.tipLeft).toBeGreaterThan(6.5);
    expect(left.arrowCentre).toBeGreaterThan(left.tipLeft);
    expect(left.arrowCentre).toBeLessThan(left.tipRight);

    await touch(app, '#left-edge', 'touchend');
    await longPress(app, '#right-edge');
    const right = await measure(app, '#right-edge');
    expect(Math.abs(right.tipRight - (right.viewportWidth - 8))).toBeLessThan(1.5);
    expect(right.arrowCentre).toBeGreaterThan(right.tipLeft);
    expect(right.arrowCentre).toBeLessThan(right.tipRight);
  });

  test('an element added after load is covered too', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await app.evaluate(() => {
      const btn = document.createElement('button');
      btn.id = 'added-later';
      btn.setAttribute('data-tooltip', 'Added after the page loaded');
      btn.textContent = 'Later';
      btn.style.cssText = 'position:fixed;top:200px;left:140px;width:64px;height:32px;';
      document.body.appendChild(btn);
    });

    await longPress(app, '#added-later');
    await expect(app.locator('#tooltip')).toBeVisible();
    await expect(app.locator('#tooltip-text')).toHaveText('Added after the page loaded');
  });

  test('a long press reveals, and the tooltip clears itself after the finger lifts', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    const tooltip = app.locator('#tooltip');
    await longPress(app, '#mid');
    await expect(tooltip).toBeVisible();

    await touch(app, '#mid', 'touchend');
    await expect(tooltip, 'the release keeps it up briefly, so the user can read it').toBeVisible();
    await expect(tooltip).toBeHidden({ timeout: AUTO_CLEAR_WAIT_MS });
  });

  test('moving the finger cancels the pending long press', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await touch(app, '#mid', 'touchstart');
    await touch(app, '#mid', 'touchmove', 60);
    await app.waitForTimeout(LONG_PRESS_WAIT_MS);
    await touch(app, '#mid', 'touchend');

    await expect(app.locator('#tooltip')).toBeHidden();
  });

  test('the tap that ends a long press does not also activate the element', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    expect(
      await longPressThenClick(app, '#mid'),
      'the reveal claimed the gesture, so its terminating tap is swallowed',
    ).toBe(false);
  });

  test('lucidos.ui.disableTooltips() stands the layer down', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await app.evaluate(() => (window as unknown as {
      lucidos: { ui: { disableTooltips: () => void } };
    }).lucidos.ui.disableTooltips());
    await expect(app.locator('html')).toHaveAttribute('data-lucidos-tooltips', 'off');

    await longPress(app, '#mid');
    expect(await tooltipOwners(app), 'the opted-out app builds no tooltip node at all').toEqual([]);
  });
});

const COLLISION_APP_ID = 'e2e-sdk-tooltip-collision';
let collisionFixture: { cleanup: () => void };

test.describe('SDK iframe tooltip: the app owns a #tooltip', () => {
  test.beforeAll(() => {
    collisionFixture = createIframeAppFixture(COLLISION_APP_ID, {
      html: `<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8">
<title>SDK tooltip collision test</title>
<link rel="stylesheet" href="/api/v1/sdk-iframe.css">
<script src="/api/v1/sdk.js"></script>
<style>${PROBE_STYLE}</style>
</head>
<body>
<button class="probe" id="mid" data-tooltip="Hello from the SDK">Middle</button>
<div id="status">init</div>
<script src="script.js"></script>
</body>
</html>
`,
      js: `
var own = document.createElement('div');
own.id = 'tooltip';
own.setAttribute('data-owner', 'app');
own.textContent = 'the app tooltip';
document.body.appendChild(own);
document.querySelector('#status').textContent = 'ready';
`,
    });
  });

  test.afterAll(() => {
    collisionFixture.cleanup();
  });

  test('the SDK stands down rather than showing a second tooltip', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(COLLISION_APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await longPress(app, '#mid');
    expect(await tooltipOwners(app), 'the app keeps its own node, and gains no second one').toEqual(['app']);
  });

  test('a long press still activates the element, since nothing was revealed', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(COLLISION_APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    expect(
      await longPressThenClick(app, '#mid'),
      'a stood-down layer shows nothing, so it must not swallow the click either',
    ).toBe(true);
  });
});

const OPT_OUT_APP_ID = 'e2e-sdk-tooltip-opt-out';
let optOutFixture: { cleanup: () => void };

test.describe('SDK iframe tooltip: markup opt-out', () => {
  test.beforeAll(() => {
    optOutFixture = createIframeAppFixture(OPT_OUT_APP_ID, {
      html: `<!DOCTYPE html>
<html data-lucidos-tooltips="off">
<head>
<meta charset="UTF-8">
<title>SDK tooltip opt-out test</title>
<link rel="stylesheet" href="/api/v1/sdk-iframe.css">
<script src="/api/v1/sdk.js"></script>
<style>${PROBE_STYLE}</style>
</head>
<body>
<button class="probe" id="mid" data-tooltip="Hello from the SDK">Middle</button>
<div id="status">init</div>
<script src="script.js"></script>
</body>
</html>
`,
      js: `document.querySelector('#status').textContent = 'ready';`,
    });
  });

  test.afterAll(() => {
    optOutFixture.cleanup();
  });

  test('data-lucidos-tooltips="off" on <html> turns the layer off', async ({ page }) => {
    const app = await gotoStandaloneApp(page, appPath(OPT_OUT_APP_ID));
    await expect(app.locator('#status')).toHaveText('ready');

    await longPress(app, '#mid');
    expect(await tooltipOwners(app)).toEqual([]);
  });
});
