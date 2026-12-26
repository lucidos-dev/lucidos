import { test, expect, type Page } from './fixtures';
import { assertHealthy, hideDashboardRail, minThreadPane, navigateToApp, openThreadDrawer, stampOverlayBuild, DRAWER_TOGGLE_LABEL } from './helpers';
import { INTERACTIVE_SELECTOR } from '../src/utils/dom';
import { ensureHomeThread, psql } from './db-helpers';

test.use({ reducedMotion: 'no-preference' });


const SETTLE_MS = 1200;
const MIN_CONTENT_PANE = 360;

const BELOW_FLOOR_X = 150;
const OPEN_DRAWER_WIDTH = 400;

test.use({ viewport: { width: 1280, height: 800 } });

async function dragDivider(page: Page, selector: string, toX: number, opts: { release?: boolean } = {}) {
  const divider = page.locator(selector);
  const box = await divider.boundingBox();
  if (!box) throw new Error(`${selector} not visible`);
  await page.mouse.move(box.x + box.width / 2, 400);
  await page.mouse.down();
  await page.mouse.move(toX, 400, { steps: 5 });
  if (opts.release !== false) await page.mouse.up();
}

async function threadPaneWidth(page: Page): Promise<number> {
  return page.evaluate(() => document.querySelector('.pane-thread')!.getBoundingClientRect().width);
}

async function drawerWidth(page: Page): Promise<number> {
  return page.evaluate(() => document.querySelector('.thread-drawer')!.getBoundingClientRect().width);
}

const MIN_LANDING_PX = 8;

async function threadHeaderLandingX(page: Page): Promise<number> {
  const run = await page.evaluate((interactive) => {
    const brand = document.querySelector('.desktop-header .pane-header-brand')?.getBoundingClientRect();
    if (!brand) return null;
    const header = document.querySelector('.app-header')!;
    const y = header.getBoundingClientRect().top + 20;
    let widest = { from: 0, to: 0 };
    let from: number | null = null;
    for (let x = Math.ceil(brand.left); x <= Math.ceil(brand.right); x++) {
      const hit = x < brand.right ? document.elementFromPoint(x, y) : null;
      const open = !!hit && header.contains(hit) && !hit.closest(interactive);
      if (open && from === null) from = x;
      if (!open && from !== null) {
        if (x - from > widest.to - widest.from) widest = { from, to: x };
        from = null;
      }
    }
    return widest;
  }, INTERACTIVE_SELECTOR);
  expect(run, 'desktop header: thread brand row not laid out').not.toBeNull();
  expect(
    run!.to - run!.from,
    `no non-interactive run left on the thread header (the widest runs from `
      + `${run!.from} to ${run!.to}): header dblclick has nowhere left to land`,
  ).toBeGreaterThanOrEqual(MIN_LANDING_PX);
  return (run!.from + run!.to) / 2;
}

async function openDrawerAndSettle(page: Page): Promise<void> {
  await openThreadDrawer(page);
  await page.waitForFunction((want) => {
    const drawer = document.querySelector('.thread-drawer');
    return !!drawer && Math.abs(drawer.getBoundingClientRect().width - want) < 1;
  }, OPEN_DRAWER_WIDTH, { timeout: 5_000 });
}

type Readout = 'width' | 'opacity';

async function armMidTransitionSample(page: Page, selector: string, property: Readout): Promise<void> {
  await page.evaluate(({ selector, property }) => {
    const el = document.querySelector(selector) as HTMLElement;
    (window as unknown as { __midTransition: Promise<number | null> }).__midTransition =
      new Promise((resolve) => {
        const timer = setTimeout(() => resolve(null), 3_000);
        const onRun = (e: TransitionEvent) => {
          if (e.target !== el || e.propertyName !== property) return;
          el.removeEventListener('transitionrun', onRun);
          clearTimeout(timer);
          const animations = el.getAnimations();
          const duration = Number(animations
            .find(a => (a as CSSTransition).transitionProperty === property)
            ?.effect?.getComputedTiming().duration ?? 0);
          for (const a of animations) {
            a.pause();
            a.currentTime = duration / 2;
          }
          const value = property === 'width'
            ? el.getBoundingClientRect().width
            : parseFloat(getComputedStyle(el).opacity);
          for (const a of animations) a.play();
          resolve(value);
        };
        el.addEventListener('transitionrun', onRun);
      });
  }, { selector, property });
}

function midTransitionSample(page: Page): Promise<number | null> {
  return page.evaluate(() =>
    (window as unknown as { __midTransition: Promise<number | null> }).__midTransition);
}

test.describe('Split layout: dividers clamp at the pane minimums', () => {
  test.beforeEach(async ({ page, context }) => {
    await assertHealthy(page);
    await context.addInitScript((width) => {
      localStorage.setItem('lucidos-split-ratio', '0.4');
      localStorage.setItem('lucidos-thread-drawer-open', 'false');
      localStorage.setItem('lucidos-thread-drawer-width', String(width));
    }, OPEN_DRAWER_WIDTH);
    await hideDashboardRail(page);
    await navigateToApp(page);
  });

  test('drag above the minimum lands exactly where released and stays', async ({ page }) => {
    await dragDivider(page, '.split-divider', 560);
    expect(Math.abs(await threadPaneWidth(page) - 560)).toBeLessThanOrEqual(2);

    await page.waitForTimeout(SETTLE_MS);
    expect(Math.abs(await threadPaneWidth(page) - 560)).toBeLessThanOrEqual(2);
  });

  test('the thread pane stops AT its minimum, during the drag and after it', async ({ page }) => {
    await dragDivider(page, '.split-divider', 2, { release: false });
    await page.evaluate(() => new Promise(requestAnimationFrame));
    const during = await threadPaneWidth(page);
    const floor = await minThreadPane(page);
    expect(Math.abs(during - floor),
      `mid-drag the thread pane sat at ${during}, not its ${floor} minimum`)
      .toBeLessThanOrEqual(2);

    await page.mouse.up();
    await page.waitForTimeout(SETTLE_MS);
    expect(Math.abs(await threadPaneWidth(page) - floor)).toBeLessThanOrEqual(2);
  });

  test('the content pane stops at ITS minimum too, at the other end', async ({ page }) => {
    const total = await page.evaluate(() =>
      document.querySelector('.split-layout')!.getBoundingClientRect().width);
    await dragDivider(page, '.split-divider', Math.round(total) + 400, { release: false });
    await page.evaluate(() => new Promise(requestAnimationFrame));
    const contentPx = total - await threadPaneWidth(page);
    expect(Math.abs(contentPx - MIN_CONTENT_PANE),
      `mid-drag the content pane sat at ${contentPx}, not its ${MIN_CONTENT_PANE} minimum`)
      .toBeLessThanOrEqual(3);

    await page.mouse.up();
    await page.waitForTimeout(SETTLE_MS);
    expect(Math.abs((total - await threadPaneWidth(page)) - MIN_CONTENT_PANE)).toBeLessThanOrEqual(3);
  });

  test('a drag NEVER collapses a pane, at either extreme', async ({ page }) => {
    const flags = () => page.evaluate(() => ({
      thread: document.documentElement.hasAttribute('data-thread-collapsed'),
      content: document.documentElement.hasAttribute('data-content-collapsed'),
      drawer: document.documentElement.hasAttribute('data-thread-drawer-open'),
    }));
    const before = await flags();

    for (const x of [2, 4000, 2]) {
      await dragDivider(page, '.split-divider', x, { release: false });
      await page.evaluate(() => new Promise(requestAnimationFrame));
      expect(await flags(), `mid-drag at x=${x}`).toEqual(before);
      await page.mouse.up();
      await page.waitForTimeout(SETTLE_MS);
      expect(await flags(), `after releasing at x=${x}`).toEqual(before);
    }
    await expect(page.locator('.pane-thread')).not.toHaveClass(/pane-collapsed/);
    await expect(page.locator('.pane-content')).not.toHaveClass(/pane-collapsed/);
  });

  test('collapse is still reachable, by double-clicking the divider', async ({ page }) => {
    await page.locator('.split-divider').dblclick();
    await expect(page.locator('.pane-thread')).toHaveClass(/pane-collapsed/, { timeout: 5_000 });
    await expect.poll(() => threadPaneWidth(page), { timeout: 5_000 }).toBeLessThanOrEqual(1);
    await page.locator('.split-divider').dblclick();
    await expect(page.locator('.pane-thread')).not.toHaveClass(/pane-collapsed/, { timeout: 5_000 });
  });

  test('header regions track the panes 1:1 while dragging', async ({ page }) => {
    await dragDivider(page, '.split-divider', 500, { release: false });

    const measure = () => page.evaluate(() => {
      const region = document.querySelector('.content-header-elements')!.getBoundingClientRect();
      const pane = document.querySelector('.pane-content')!.getBoundingClientRect();
      return Math.abs(region.left - pane.left);
    });

    await page.evaluate(() => new Promise(requestAnimationFrame));
    expect(await measure()).toBeLessThanOrEqual(1.5);

    await page.mouse.move(820, 400, { steps: 2 });
    await page.evaluate(() => new Promise(requestAnimationFrame));
    expect(await measure()).toBeLessThanOrEqual(1.5);

    await page.mouse.up();
  });

  test('the drawer stops AT its floor, during the drag and after it', async ({ page }) => {
    await openDrawerAndSettle(page);
    await dragDivider(page, '.drawer-divider', BELOW_FLOOR_X, { release: false });
    await page.evaluate(() => new Promise(requestAnimationFrame));
    const during = await drawerWidth(page);
    expect(during, `mid-drag the drawer sat at ${during}, below where it can rest`)
      .toBeGreaterThan(BELOW_FLOOR_X + 2);

    await page.mouse.up();
    await page.waitForTimeout(SETTLE_MS);
    const settled = await drawerWidth(page);
    expect(settled, 'the drawer moved after release').toBe(during);
    expect(settled, 'the drag never moved the drawer, so this is not the floor')
      .toBeLessThan(OPEN_DRAWER_WIDTH - 40);
    const fits = await page.evaluate(() => {
      const header = Array.from(document.querySelectorAll('.threads-header'))
        .find(h => h.getBoundingClientRect().width > 0) as HTMLElement | undefined;
      if (!header) return null;
      const search = header.querySelector('button[aria-label="Search threads"]') as HTMLElement;
      const title = header.querySelector('.threads-header-title') as HTMLElement;
      return {
        searchInside: search.getBoundingClientRect().right
          <= header.getBoundingClientRect().right + 1,
        titleWidth: title.getBoundingClientRect().width,
      };
    });
    expect(fits, 'visible threads-header').not.toBeNull();
    expect(fits!.searchInside, 'the Search button overflows the drawer at its floor').toBe(true);
    expect(fits!.titleWidth, 'no room left for the title at the floor').toBeGreaterThan(20);
  });

  test('dragging the drawer hard shut does NOT close it; the toggle still does', async ({ page }) => {
    await openDrawerAndSettle(page);
    await dragDivider(page, '.drawer-divider', BELOW_FLOOR_X);
    await page.waitForTimeout(SETTLE_MS);
    const floor = await drawerWidth(page);

    await dragDivider(page, '.drawer-divider', -200);
    await page.waitForTimeout(SETTLE_MS);
    await expect(page.locator('.thread-drawer')).not.toHaveClass(/thread-drawer-collapsed/);
    expect(await drawerWidth(page)).toBe(floor);

    await page.locator(`button[aria-label^="${DRAWER_TOGGLE_LABEL}"]:visible`).first().click();
    await expect(page.locator('.thread-drawer')).toHaveClass(/thread-drawer-collapsed/, { timeout: 5_000 });
    await openThreadDrawer(page);
    await expect.poll(() => drawerWidth(page), { timeout: 5_000 }).toBeGreaterThanOrEqual(floor - 1);
  });

  test('widening the drawer stops at the thread pane\'s minimum, not past it', async ({ page }) => {
    await page.setViewportSize({ width: 1600, height: 800 });
    await openDrawerAndSettle(page);
    await dragDivider(page, '.split-divider', 1200);
    await page.waitForTimeout(SETTLE_MS);
    await expect(page.locator('.pane-content'), 'the Canvas yielded before the drag')
      .not.toHaveClass(/pane-collapsed/);

    await dragDivider(page, '.drawer-divider', 1500, { release: false });
    await page.evaluate(() => new Promise(requestAnimationFrame));
    const during = await threadPaneWidth(page);
    const floor = await minThreadPane(page);
    expect(during, `mid-drag the thread pane sat at ${during}`)
      .toBeGreaterThanOrEqual(floor - 2);
    expect(await drawerWidth(page), 'the drawer never widened, so no clamp was reached')
      .toBeGreaterThan(OPEN_DRAWER_WIDTH + 100);
    const content = await page.evaluate(() =>
      document.querySelector('.pane-content')!.getBoundingClientRect().width);
    expect(content, `the drawer took its width from the Canvas, which sat at ${content}`)
      .toBeGreaterThanOrEqual(MIN_CONTENT_PANE);

    await page.mouse.up();
    await page.waitForTimeout(SETTLE_MS);
    expect(await threadPaneWidth(page)).toBeGreaterThanOrEqual(floor - 2);
  });

  test('drawer toggle slides the drawer header shut with the drawer — no pop', async ({ page }) => {
    await openDrawerAndSettle(page);

    await armMidTransitionSample(page, '.threads-header', 'width');
    await page.locator(`button[aria-label^="${DRAWER_TOGGLE_LABEL}"]:visible`).first().click();
    const mid = await midTransitionSample(page);
    expect(mid, 'the drawer header never transitioned its width: it popped shut').not.toBeNull();
    expect(mid!).toBeGreaterThan(20);
    expect(mid!).toBeLessThan(280);

    await expect.poll(
      () => page.evaluate(() => {
        const header = document.querySelector('.threads-header');
        if (!header) return -1;
        return header.getBoundingClientRect().width;
      }),
      { timeout: 5_000 },
    ).toBeLessThanOrEqual(1);
    await expect.poll(
      () => page.evaluate(() =>
        getComputedStyle(document.querySelector('.threads-header')!).visibility),
      { timeout: 2_000 },
    ).toBe('hidden');
  });

  test('maximizing the content pane fades the thread-side header instead of popping it', async ({ page }) => {
    await armMidTransitionSample(page, '.desktop-header .pane-header-brand', 'opacity');
    await page.locator('.split-divider').dblclick();
    const mid = await midTransitionSample(page);
    expect(mid, 'the thread-side header never faded: it popped out').not.toBeNull();
    expect(mid!).toBeGreaterThan(0.05);
    expect(mid!).toBeLessThan(0.95);

    await expect.poll(
      () => page.evaluate(() => {
        const brand = document.querySelector('.desktop-header .pane-header-brand');
        if (!brand) return -1;
        return parseFloat(getComputedStyle(brand).opacity);
      }),
      { timeout: 5_000 },
    ).toBe(0);
    await expect.poll(
      () => page.evaluate(() =>
        getComputedStyle(document.querySelector('.desktop-header .pane-header-brand')!).visibility),
      { timeout: 2_000 },
    ).toBe('hidden');
  });

  for (const home of ['with', 'without'] as const) {
    test(`maximizing the thread pane animates the pane body, not just the header (${home} a home thread)`, async ({ page }) => {
      if (home === 'with') ensureHomeThread();
      else psql('DELETE FROM thread_summaries WHERE is_home');
      await navigateToApp(page);
      await expect(page.locator('.desktop-header .home-thread-btn')).toHaveCount(home === 'with' ? 1 : 0);

      const startWidth = await threadPaneWidth(page);
      expect(startWidth).toBeLessThan(700);

      const header = page.locator('.app-header');
      const headerBox = await header.boundingBox();
      if (!headerBox) throw new Error('.app-header not visible');
      const gapX = await threadHeaderLandingX(page);
      await header.dblclick({ position: { x: gapX - headerBox.x, y: 20 } });

      await page.waitForFunction(() => {
        const w = document.querySelector('.pane-thread')!.getBoundingClientRect().width;
        return w > 650 && w < 1150;
      }, undefined, { timeout: 2_000 });

      await expect.poll(() => threadPaneWidth(page), { timeout: 5_000 }).toBeGreaterThan(1150);
    });
  }
});

const WIDE_DRAWER = 500;

async function openDrawerAtWidth(page: Page, width: number): Promise<void> {
  await openThreadDrawer(page);
  await page.waitForFunction((w) => {
    const drawer = document.querySelector('.thread-drawer');
    return !!drawer && Math.abs(drawer.getBoundingClientRect().width - w) < 1;
  }, width, { timeout: 5_000 });
}

async function threadsHeaderGeometry(page: Page) {
  const geo = await page.evaluate(() => {
    const band = document.querySelector('.desktop-header .threads-header');
    const title = band?.querySelector('.threads-header-title');
    const grouping = band?.querySelector('.grouping-btn');
    const filter = band?.querySelector('button[aria-label="Filter threads"]');
    const search = band?.querySelector('button[aria-label="Search threads"]');
    if (!band || !title || !grouping || !filter || !search) return null;
    const b = band.getBoundingClientRect();
    const t = title.getBoundingClientRect();
    return {
      bandCentre: b.left + b.width / 2,
      titleCentre: t.left + t.width / 2,
      titleLeft: t.left,
      titleRight: t.right,
      titleWidth: t.width,
      groupingRight: grouping.getBoundingClientRect().right,
      filterRight: filter.getBoundingClientRect().right,
      searchLeft: search.getBoundingClientRect().left,
    };
  });
  expect(geo, 'desktop threads header not laid out').not.toBeNull();
  return geo!;
}

test.describe('Threads header: a pane-centred title, and a band that answers no double-click', () => {
  test.use({ viewport: { width: 1440, height: 800 } });

  test.beforeEach(async ({ page, context }) => {
    await assertHealthy(page);
    await context.addInitScript((w) => {
      localStorage.setItem('lucidos-split-ratio', '0.4');
      localStorage.setItem('lucidos-thread-drawer-open', 'false');
      localStorage.setItem('lucidos-thread-drawer-width', String(w));
    }, WIDE_DRAWER);
    await hideDashboardRail(page);
    await navigateToApp(page);
  });

  test('the title centres on the drawer pane, not on the gap between the icons', async ({ page }) => {
    await openDrawerAtWidth(page, WIDE_DRAWER);

    const web = await threadsHeaderGeometry(page);
    expect(Math.abs(web.titleCentre - web.bandCentre),
      `title centred at ${web.titleCentre.toFixed(1)}, the drawer pane at ${web.bandCentre.toFixed(1)}`)
      .toBeLessThanOrEqual(1);
    expect(web.titleWidth, 'the title clamped away to nothing').toBeGreaterThan(20);
    expect(web.titleLeft, 'the title runs under the Filter button').toBeGreaterThanOrEqual(web.filterRight);
    expect(web.titleRight, 'the title runs under the Search button').toBeLessThanOrEqual(web.searchLeft);

    await stampOverlayBuild(page);
    await page.waitForTimeout(SETTLE_MS);

    const overlay = await threadsHeaderGeometry(page);
    expect(overlay.groupingRight, 'the lights reserve did not apply, so this proves nothing')
      .toBeGreaterThan(web.groupingRight + 40);
    expect(Math.abs(overlay.titleCentre - overlay.bandCentre),
      `with the lights reserve applied the title centred at ${overlay.titleCentre.toFixed(1)}, `
        + `the drawer pane at ${overlay.bandCentre.toFixed(1)}`)
      .toBeLessThanOrEqual(1);
    expect(overlay.titleWidth, 'the title clamped away to nothing').toBeGreaterThan(20);
    expect(overlay.titleLeft, 'the title runs under the Filter button')
      .toBeGreaterThanOrEqual(overlay.filterRight);
    expect(overlay.titleRight, 'the title runs under the Search button')
      .toBeLessThanOrEqual(overlay.searchLeft);
  });

  test('double-clicking the drawer header changes no pane geometry', async ({ page }) => {
    await openDrawerAtWidth(page, WIDE_DRAWER);

    const ratio = () => page.evaluate(() =>
      document.documentElement.style.getPropertyValue('--split-ratio'));
    const before = await ratio();
    expect(before, 'SplitLayout publishes the ratio to CSS; nothing to compare against').not.toBe('');

    await page.locator('.desktop-header .threads-header-title').dblclick();
    await page.waitForTimeout(SETTLE_MS);

    expect(await ratio(), 'the drawer header maximized a pane group').toBe(before);
    await expect(page.locator('.pane-content')).not.toHaveClass(/pane-collapsed/);
    await expect(page.locator('.pane-thread')).not.toHaveClass(/pane-collapsed/);
    expect(Math.abs(await drawerWidth(page) - WIDE_DRAWER)).toBeLessThanOrEqual(1);

    const header = page.locator('.app-header');
    const box = await header.boundingBox();
    if (!box) throw new Error('.app-header not visible');
    await header.dblclick({ position: { x: WIDE_DRAWER / 2, y: box.height - 2 } });
    await page.waitForTimeout(SETTLE_MS);

    expect(await ratio(), 'the sliver above/below the control row still moved the split')
      .toBe(before);
    await expect(page.locator('.pane-content')).not.toHaveClass(/pane-collapsed/);
  });
});
