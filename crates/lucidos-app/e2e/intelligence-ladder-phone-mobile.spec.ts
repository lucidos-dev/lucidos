import { test, expect } from './fixtures';
import { apiRequest, assertHealthy, navigateToApp, openSettingsView } from './helpers';

const LADDER_KEY = 'intelligence_ladder_claude_code';

test.afterEach(async ({ page }) => {
  await apiRequest(page).delete(`/api/v1/preferences?key=${LADDER_KEY}`);
});

test('the ladder fits the phone and a held rung drags to a new place', async ({ page }) => {
  const writes: string[] = [];
  page.on('request', (req) => {
    if (req.method() === 'PUT' && req.url().includes(`key=${LADDER_KEY}`)) writes.push(req.url());
  });
  await assertHealthy(page);
  await navigateToApp(page);
  await openSettingsView(page, 'intelligence');

  const section = page.locator('.ladder-section', {
    has: page.locator('[data-search-anchor="intelligence:ladder-claude-code"]'),
  });
  const rows = section.locator('.ladder-row');
  await expect(rows.first()).toBeVisible();
  const names = () => rows.locator('.title').allTextContents();

  const overflow = await section.evaluate((el) => el.scrollWidth - el.clientWidth);
  expect(overflow, 'the ladder scrolls sideways').toBeLessThanOrEqual(0);
  await expect(section.locator('.ladder-head')).toBeHidden();
  const arrowBox = await rows.first().locator('.ladder-move').first().boundingBox();
  expect(arrowBox?.width, 'the arrows show on a phone').toBeLessThanOrEqual(1);
  await expect(rows.first().locator('.ladder-cell-label').first()).toBeVisible();

  const before = await names();
  expect(before.length).toBeGreaterThan(2);

  const titleBox = () => rows.first().locator('.title').boundingBox();
  const settle = async () => {
    await rows.first().evaluate((el) => el.scrollIntoView({ block: 'center' }));
    let last: number | undefined;
    await expect.poll(async () => {
      const now = (await titleBox())?.y;
      const still = now === last;
      last = now;
      return still;
    }, { intervals: [300] }).toBe(true);
    return (await titleBox())!;
  };

  const swipeFrom = await settle();
  await page.mouse.move(swipeFrom.x + 60, swipeFrom.y + 4);
  await page.mouse.down();
  await page.mouse.move(swipeFrom.x + 60, swipeFrom.y + 80, { steps: 4 });
  await page.mouse.up();
  expect(await names()).toEqual(before);
  expect(writes, 'a swipe saved an order').toHaveLength(0);

  const first = await settle();
  const third = (await rows.nth(2).boundingBox())!;
  const write = page.waitForRequest((req) => req.method() === 'PUT' && req.url().includes(`key=${LADDER_KEY}`));
  await page.mouse.move(first.x + 60, first.y + 4);
  await page.mouse.down();
  await page.waitForTimeout(700);
  await expect(rows.first()).toHaveClass(/ladder-row-lifted/);
  await page.mouse.move(first.x + 60, third.y + third.height / 2, { steps: 8 });
  await page.mouse.up();
  await write;

  await expect.poll(names).not.toEqual(before);
  expect((await names())[0]).not.toBe(before[0]);
  expect(writes, 'one drag, one write').toHaveLength(1);
});

test('finds and enables an unestimated Codex effort without scrolling the catalogue', async ({ page }) => {
  const key = 'intelligence_ladder_codex';
  await assertHealthy(page);
  await navigateToApp(page);
  await openSettingsView(page, 'intelligence');
  const section = page.locator('.ladder-section', {
    has: page.locator('[data-search-anchor="intelligence:ladder-codex"]'),
  });
  const served = await (await page.request.get('/api/v1/intelligence-ladder?surface=codex')).json();
  const rungs: { model: string; model_group?: string; effort: string; label: string; on: boolean; estimated: boolean }[] = served.rungs;
  const pick = rungs.find(candidate => {
    const efforts = rungs.filter(r => r.model === candidate.model);
    const terms = candidate.label.toLowerCase().split(/\s+/);
    const others = rungs.filter(r => r.model !== candidate.model);
    return !candidate.model_group
      && efforts.every(r => !r.on && !r.estimated)
      && efforts.some(r => r.effort === 'max')
      && others.every(r => !terms.every(term => `${r.label} ${r.model} ${r.model_group ?? ''}`.toLowerCase().includes(term)));
  });
  expect(pick, 'Codex serves a wholly off, unestimated model with a max effort that only its own label matches').toBeDefined();
  const { model, label } = pick!;
  const efforts = rungs.filter(r => r.model === model).length;
  await section.getByRole('textbox', { name: 'Find a model or effort' }).fill(label);
  await expect(section.getByRole('status')).toHaveText('No matching rungs');
  const off = section.getByRole('button', { name: `Off (${efforts})` });
  await off.click();
  const group = section.getByRole('group', { name: label, exact: true });
  await expect(group.getByText('Not estimated', { exact: true })).toHaveCount(1);
  await expect(group.getByRole('checkbox')).toHaveCount(efforts);
  await expect.poll(() => section.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0);

  await section.getByRole('button', { name: 'Filter by effort' }).click();
  await page.locator('.dropdown-option').getByText('Effort: max', { exact: true }).click();
  await expect(group.getByRole('checkbox')).toHaveCount(1);
  const max = section.getByRole('checkbox', { name: `${label} at max on the ladder`, exact: true });
  const toggle = group.locator('label.toggle-switch');
  await toggle.evaluate(element => element.scrollIntoView({ block: 'center' }));
  try {
    const saved = page.waitForResponse(res => res.request().method() === 'PUT' && res.url().includes(`key=${key}`));
    await toggle.click();
    expect((await saved).ok()).toBe(true);
    await expect(max).toHaveCount(0);
    await section.getByRole('button', { name: 'On (1)' }).click();
    await expect(max).toBeChecked();
  } finally {
    await apiRequest(page).delete(`/api/v1/preferences?key=${key}`);
  }
});
