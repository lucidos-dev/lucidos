import { test, expect } from './fixtures';
import { appPath, createIframeAppFixture } from './db-helpers';
import { gotoStandaloneApp } from './helpers';
import type { Page } from '@playwright/test';

const APP_ID = 'e2e-sdk-select-test';
let fixture: ReturnType<typeof createIframeAppFixture>;

test.use({ reducedMotion: 'no-preference' });

async function openApp(page: Page) {
  const app = await gotoStandaloneApp(page, appPath(APP_ID));
  await expect(app.locator('#status')).toHaveText('ready');
  return app;
}

test.beforeAll(() => {
  fixture = createIframeAppFixture(APP_ID, {
    html: `<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>SDK controls test</title>
<link rel="stylesheet" href="/api/v1/sdk-iframe.css">
<link rel="stylesheet" href="fixture.css">
<script src="/api/v1/sdk.js"></script>
</head>
<body>
<div><button id="outside">Outside</button></div>
<div id="programmatic"></div><input id="next-control" aria-label="Next field">
<form id="enhance-form">
  <label for="native-select">Status</label>
  <select class="lucidos-select" id="native-select" name="status" required>
    <option value="">Choose…</option>
    <option value="todo">To do</option>
    <option value="done">Done</option>
  </select>
  <button id="submit">Submit</button><button type="reset">Reset</button>
</form>
<div id="status">init</div><output id="last-change"></output><output id="native-change"></output>
<dialog id="modal" class="surface">
  <div class="spacer"></div><div id="modal-select"></div><div class="spacer"></div>
</dialog>
<div class="search-field" id="search"><input type="search" class="search-field-input" aria-label="Search"></div>
<input class="text-input" id="text-input" aria-label="Name" value="Ada">
<div class="segmented-control" id="segmented" role="group" aria-label="Metric">
  <button type="button" class="segmented-btn active">Cost</button>
  <button type="button" class="segmented-btn">Calls</button>
</div>
<div class="pill-bar" id="pills" role="group" aria-label="Filter">
  <button type="button" class="pill-bar-btn active">All</button>
  <button type="button" class="pill-bar-btn">Open</button>
</div>
<div id="controls">
  <button id="bare">Bare</button><button class="save">Save</button>
  <button class="action-btn action-btn-secondary">Action</button><button class="icon-btn">×</button>
  <button class="surface-back">Back</button><button class="surface-close icon-btn">×</button>
  <button class="list-row-add-card">Add</button>
</div>
<section data-lucidos-disclosure>
  <button class="disclosure-trigger" aria-expanded="false">Details</button>
  <div class="disclosure" style="display: grid" hidden><div class="disclosure-body"><input aria-label="Draft" value="draft"></div></div>
</section>
<script src="script.js"></script>
</body>
</html>`,
    extra: { 'fixture.css': `
#programmatic { display: inline-block; width: 8rem; }
#modal { box-sizing: border-box; width: min(18rem, 84vw); height: min(17rem, 54vh); padding: 0.75rem; overflow: auto; }
#modal-select { display: flex; justify-content: flex-end; }
.spacer { height: 15rem; }
.save { margin-inline-start: 0.25rem; }
` },
    js: `
const ui = lucidos.ui;
const byId = id => document.getElementById(id);
const select = ui.Select.create({
  options: [
    { value: 'apple', label: 'Apple' },
    { value: 'berry', label: 'Berry', disabled: true },
    { value: 'banana', label: 'Banana with a long label that must shrink inside the field' },
    { value: 'cherry', label: 'Cherry' },
  ],
  value: 'apple', ariaLabel: 'Fruit', id: 'fruit',
  onChange: value => { byId('last-change').textContent = value; },
});
byId('programmatic').append(select.element);
window.fruit = select;
const [enhanced] = ui.enhanceSelects(byId('enhance-form'));
window.enhanced = enhanced;
byId('native-select').addEventListener('change', e => { byId('native-change').textContent = e.target.value; });
byId('enhance-form').addEventListener('submit', e => { e.preventDefault(); e.target.dataset.submitted = 'yes'; });
byId('outside').addEventListener('pointerdown', e => { e.currentTarget.dataset.pressed = 'yes'; });
byId('outside').addEventListener('click', e => { e.currentTarget.dataset.clicked = 'yes'; });
const modalSelect = ui.Select.create({
  ariaLabel: 'Modal option', value: '1',
  options: Array.from({ length: 20 }, (_, i) => ({ value: String(i + 1), label: 'Option ' + (i + 1) })),
});
byId('modal-select').append(modalSelect.element);
window.modalSelect = modalSelect;
window.disclosure = ui.enhanceDisclosures()[0];
byId('status').textContent = 'ready';`,
  });
});

test.afterAll(() => fixture.cleanup());

test('keeps focus on the combobox while typeahead and navigation move only the highlight', async ({ page }) => {
  const app = await openApp(page);
  const trigger = app.getByRole('combobox', { name: 'Fruit' });
  const list = app.getByRole('listbox');
  const banana = list.getByRole('option', { name: /^Banana/ });
  const apple = list.getByRole('option', { name: 'Apple' });

  await trigger.press('b');
  await expect(list).toBeVisible();
  await expect(trigger).toBeFocused();
  expect(await trigger.getAttribute('aria-controls')).toBe(await list.getAttribute('id'));
  expect(await trigger.getAttribute('aria-activedescendant')).toBe(await banana.getAttribute('id'));
  await expect(banana).toHaveAttribute('aria-selected', 'false');
  await expect(apple).toHaveAttribute('aria-selected', 'true');
  const berry = list.getByRole('option', { name: 'Berry' });
  await expect(berry).toHaveAttribute('aria-disabled', 'true');
  await expect(berry).toHaveCSS('cursor', 'not-allowed');
  await expect(berry).toHaveCSS('text-transform', 'none');
  await trigger.press('End');
  expect(await trigger.getAttribute('aria-activedescendant')).toBe(await list.getByRole('option', { name: 'Cherry' }).getAttribute('id'));
  await trigger.press('Home');
  expect(await trigger.getAttribute('aria-activedescendant')).toBe(await apple.getAttribute('id'));
  await trigger.press('ArrowDown');
  await trigger.press('Tab');
  await expect(list).toHaveCount(0);
  await expect(app.locator('#next-control')).toBeFocused();
  await expect(trigger.locator('.dropdown-sizer > :first-child')).toHaveText('Apple');

  await trigger.press('Space');
  await trigger.press('ArrowDown');
  await trigger.press('Space');
  await expect(list).toHaveCount(0);
  await expect(app.locator('#last-change')).toHaveText('banana');
  await trigger.click();
  await list.getByRole('option', { name: 'Cherry' }).click();
  await expect(app.locator('#last-change')).toHaveText('cherry');
});

test('enhances a labelled required field and preserves native form state, events, and teardown', async ({ page }) => {
  const app = await openApp(page);
  const native = app.locator('#native-select');
  const trigger = app.getByRole('combobox', { name: 'Status' });
  const label = app.locator('label[for=native-select]');
  await expect(native).toHaveAttribute('aria-hidden', 'true');
  await expect(native).toHaveCSS('opacity', '0');
  await expect(native).toHaveCSS('position', 'absolute');
  expect(await app.evaluate(() => document.adoptedStyleSheets.length)).toBe(0);
  await native.evaluate(el => { (el as HTMLSelectElement).style.cssText = 'width: 100%; opacity: 1'; });
  await expect(native).toHaveCSS('opacity', '0');
  await expect(trigger).toHaveAttribute('aria-required', 'true');
  await label.click();
  await expect(trigger).toBeFocused();
  const next = app.locator('#next-control');
  await next.focus();
  expect(await native.evaluate(el => (el as HTMLSelectElement).form!.checkValidity())).toBe(false);
  await expect(next).toBeFocused();
  await native.evaluate(el => (el as HTMLSelectElement).form!.requestSubmit());
  await expect(trigger).toBeFocused();
  await expect(trigger).toHaveAttribute('aria-invalid', 'true');
  await next.focus();
  await app.locator('#submit').click();
  await expect(trigger).toBeFocused();
  await trigger.click();
  await app.getByRole('option', { name: 'Done' }).click();
  await expect(native).toHaveValue('done');
  await expect(app.locator('#native-change')).toHaveText('done');
  await expect(trigger).not.toHaveAttribute('aria-invalid', 'true');
  await app.locator('#submit').click();
  await expect(app.locator('#enhance-form')).toHaveAttribute('data-submitted', 'yes');

  const imperative = await app.evaluate(() => {
    const select = document.querySelector<HTMLSelectElement>('#native-select')!;
    const sdk = window as unknown as { enhanced: { setValue(value: string): void; getValue(): string } };
    let events = 0;
    select.addEventListener('change', () => events++);
    select.addEventListener('input', () => events++);
    sdk.enhanced.setValue('todo');
    return [sdk.enhanced.getValue(), new FormData(select.form!).get('status'), events];
  });
  expect(imperative).toEqual(['todo', 'todo', 0]);
  await native.evaluate(el => {
    const select = el as HTMLSelectElement;
    select.required = false;
    select.setAttribute('aria-label', 'Progress');
  });
  await app.getByRole('button', { name: 'Reset' }).click();
  const renamed = app.getByRole('combobox', { name: 'Progress' });
  await expect(renamed).not.toHaveAttribute('aria-required', 'true');
  await expect(renamed.locator('.dropdown-sizer > :first-child')).toHaveText('Choose…');
  await app.evaluate(() => (window as unknown as { enhanced: { destroy(): void } }).enhanced.destroy());
  await expect(native).toBeVisible();
  await expect(native).toHaveCSS('opacity', '1');
  expect(await native.evaluate(el => (el as HTMLSelectElement).style.cssText)).toBe('width: 100%; opacity: 1;');
  await expect(native).not.toHaveAttribute('aria-hidden');
  await app.evaluate(() => (window as unknown as { lucidos: { ui: { enhanceSelects(root: ParentNode): void } } })
    .lucidos.ui.enhanceSelects(document.querySelector('form')!));
  await expect(renamed).toBeVisible();
  await expect(native).toHaveAttribute('aria-hidden', 'true');
  await expect(native).toHaveCSS('opacity', '0');
});

test('dismisses on an outside press without activating the underlying button', async ({ page }, testInfo) => {
  const app = await openApp(page);
  const trigger = app.getByRole('combobox', { name: 'Fruit' });
  await trigger.click();
  await expect(app.getByRole('listbox')).toBeVisible();
  const outside = app.locator('#outside');
  if (testInfo.project.name.startsWith('mobile')) await outside.tap();
  else await outside.click();
  await expect(app.getByRole('listbox')).toHaveCount(0);
  await expect(outside).not.toHaveAttribute('data-pressed');
  await expect(outside).not.toHaveAttribute('data-clicked');
});

test('repositions the menu when app content moves the trigger', async ({ page }) => {
  const app = await openApp(page);
  const trigger = app.getByRole('combobox', { name: 'Fruit' });
  const menu = app.getByRole('listbox');
  await trigger.click();
  await expect(menu).toBeVisible();
  const gap = async () => (await menu.boundingBox())!.y - (await trigger.boundingBox())!.y;
  const initialGap = await gap();
  await trigger.evaluate(el => {
    const notice = document.createElement('div');
    notice.style.height = '3rem';
    el.closest('#programmatic')!.before(notice);
  });
  await expect.poll(async () => Math.abs(await gap() - initialGap)).toBeLessThan(1);
});

test('Escape stays local and programmatic dialog close releases a Select for reuse', async ({ page }) => {
  const app = await openApp(page);
  await page.evaluate(() => window.addEventListener('message', event => {
    if (event.data?.type === 'lucidos:keydown' && event.data.key === 'Escape') document.body.dataset.forwardedEscape = 'yes';
  }));
  const dialog = app.locator('#modal');
  await dialog.evaluate(el => { (el as HTMLDialogElement).showModal(); el.scrollTop = 125; });
  const trigger = dialog.getByRole('combobox', { name: 'Modal option' });
  await trigger.click();
  await expect(dialog.getByRole('listbox')).toBeVisible();
  await trigger.press('Escape');
  await expect(dialog.getByRole('listbox')).toHaveCount(0);
  await expect(dialog).toBeVisible();
  await expect(trigger).toBeFocused();
  await expect(page.locator('body')).not.toHaveAttribute('data-forwarded-escape');

  await trigger.click();
  await expect(dialog.getByRole('listbox')).toBeVisible();
  await dialog.evaluate(el => (el as HTMLDialogElement).close());
  await expect(app.locator('[role=listbox]')).toHaveCount(0);
  await expect(dialog.locator('.dropdown-trigger')).toHaveAttribute('aria-expanded', 'false');
  await app.locator('#next-control').press('Escape');
  await expect(page.locator('body')).toHaveAttribute('data-forwarded-escape', 'yes');
  await dialog.evaluate(el => { (el as HTMLDialogElement).showModal(); el.scrollTop = 125; });
  await trigger.click();
  await dialog.getByRole('option', { name: 'Option 2', exact: true }).click();
  await expect(trigger.locator('.dropdown-sizer > :first-child')).toHaveText('Option 2');
  await expect(dialog.getByRole('listbox')).toHaveCount(0);
});

test('opening a modal releases an open Select before the next Escape', async ({ page }) => {
  const app = await openApp(page);
  await app.locator('#programmatic .dropdown-trigger').click();
  await expect(app.getByRole('listbox')).toBeVisible();
  const dialog = app.locator('#modal');
  await dialog.evaluate(el => (el as HTMLDialogElement).showModal());
  await expect(app.getByRole('listbox', { includeHidden: true })).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(dialog).not.toBeVisible();
});

test('a Select in a shadow root inside a modal dialog stays clickable', async ({ page }) => {
  const app = await openApp(page);
  const dialog = app.locator('#modal');
  await dialog.evaluate(el => {
    const host = document.createElement('div');
    host.id = 'shadow-host';
    el.prepend(host);
    const shadow = host.attachShadow({ mode: 'open' });
    shadow.innerHTML = '<select class="lucidos-select" aria-label="Shadow field"><option>One</option><option>Two</option></select>';
    (window as unknown as { lucidos: { ui: { enhanceSelects(root: ParentNode): void } } }).lucidos.ui.enhanceSelects(shadow);
    (el as HTMLDialogElement).showModal();
  });
  const field = app.locator('#shadow-host select');
  await expect(field).toHaveCSS('opacity', '0');
  await dialog.getByRole('combobox', { name: 'Shadow field' }).click();
  await dialog.getByRole('option', { name: 'Two' }).click();
  await expect(field).toHaveValue('Two');
});

for (const { name, fallback, transform } of [
  { name: 'manual popover', fallback: false, transform: '' },
  { name: 'untransformed fallback', fallback: true, transform: '' },
  { name: 'translated fallback', fallback: true, transform: 'translate(9px, 6px)' },
  { name: 'scaled fallback', fallback: true, transform: 'scale(0.9)' },
  { name: 'partially offscreen fallback', fallback: true, transform: 'translateY(36vh) scale(0.9)' },
]) {
  test(`places and scrolls a clickable menu in a modal: ${name}`, async ({ page }) => {
    const app = await openApp(page);
    const dialog = app.locator('#modal');
    await dialog.evaluate((el, { fallback, transform }) => {
      if (fallback) Object.defineProperty(HTMLElement.prototype, 'showPopover', { configurable: true, value: undefined });
      const element = el as HTMLDialogElement;
      element.style.transform = transform;
      element.showModal();
      element.scrollTop = 164;
    }, { fallback, transform });
    const trigger = dialog.getByRole('combobox', { name: 'Modal option' });
    const menu = dialog.getByRole('listbox');
    await trigger.click();
    await expect(menu).toBeVisible();
    if (!fallback) await expect(menu).toHaveAttribute('popover', 'manual');
    const bounds = await menu.evaluate(el => {
      const r = el.getBoundingClientRect();
      const viewport = window.visualViewport;
      const left = viewport?.offsetLeft ?? 0;
      const top = viewport?.offsetTop ?? 0;
      return { menu: [r.left, r.top, r.right, r.bottom], view: [left, top,
        left + (viewport?.width ?? innerWidth), top + (viewport?.height ?? innerHeight)] };
    });
    expect(bounds.menu[0]).toBeGreaterThanOrEqual(bounds.view[0]);
    expect(bounds.menu[1]).toBeGreaterThanOrEqual(bounds.view[1]);
    expect(bounds.menu[2]).toBeLessThanOrEqual(bounds.view[2]);
    expect(bounds.menu[3]).toBeLessThanOrEqual(bounds.view[3]);
    if (transform) {
      const intersection = await menu.evaluate(el => {
        const panel = el.getBoundingClientRect();
        const owner = el.closest('dialog')!.getBoundingClientRect();
        return panel.left >= owner.left && panel.right <= owner.right && panel.top >= owner.top && panel.bottom <= owner.bottom;
      });
      expect(intersection).toBe(true);
    }
    if (!transform) {
      const start = (await menu.boundingBox())!.y;
      await dialog.evaluate(el => { el.scrollTop += 17; });
      await expect.poll(async () => (await menu.boundingBox())!.y).not.toBeCloseTo(start, 0);
    }
    await trigger.press('End');
    await menu.getByRole('option', { name: 'Option 20' }).click();
    await expect(menu).toHaveCount(0);
    await expect(trigger.locator('.dropdown-sizer > :first-child')).toHaveText('Option 20');
  });
}

test('serves shared control chrome, search focus, and coarse-pointer touch floors', async ({ page }, testInfo) => {
  const app = await openApp(page);
  const search = app.locator('#search');
  const initial = await search.evaluate(el => {
    const style = getComputedStyle(el);
    return { padding: parseFloat(style.paddingInlineStart), rem: parseFloat(getComputedStyle(document.documentElement).fontSize), shadow: style.boxShadow };
  });
  expect(initial.padding).toBeCloseTo(initial.rem * 0.75);
  await app.getByRole('searchbox').focus();
  await expect.poll(() => search.evaluate(el => getComputedStyle(el).boxShadow)).not.toBe(initial.shadow);
  const [bare, save, neutral] = await app.locator('#bare, .save, .action-btn-secondary').evaluateAll(buttons => buttons.map(el => {
    const css = getComputedStyle(el);
    return [css.backgroundColor, css.borderTopStyle, css.borderRadius, css.fontSize];
  }));
  expect(save).toEqual(bare);
  expect(bare.slice(0, 3)).toEqual(neutral.slice(0, 3));
  expect(bare[1]).toBe('solid');

  if (testInfo.project.name.startsWith('mobile')) {
    expect(await app.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(true);
    const hitBox = (el: Element) => {
      const face = el.getBoundingClientRect();
      const slop = getComputedStyle(el, '::before');
      const slopHeight = slop.content === 'none' ? 0 : parseFloat(slop.height) || 0;
      const slopWidth = slop.content === 'none' ? face.width : parseFloat(slop.width) || face.width;
      return { face: face.height, height: Math.max(face.height, slopHeight), faceWidth: face.width, width: slopWidth };
    };
    for (const selector of ['.action-btn', '.icon-btn:not(.surface-close)', '#fruit', '#bare', '.save']) {
      expect((await app.locator(selector).evaluate(hitBox)).height, selector).toBeGreaterThanOrEqual(36);
    }
    const touchFace = await app.evaluate(() => {
      const probe = document.createElement('div');
      probe.style.height = 'var(--touch-control-height)';
      document.body.append(probe);
      const height = probe.getBoundingClientRect().height;
      probe.remove();
      return height;
    });
    expect(touchFace, 'the app frame defines --touch-control-height').toBeGreaterThan(0);
    for (const selector of ['.action-btn', '#fruit', '#segmented', '#pills .pill-bar-btn', '#search', '#text-input']) {
      const face = (await app.locator(selector).first().evaluate(hitBox)).face;
      expect(face, `${selector} takes the shared touch face`).toBeCloseTo(touchFace, 0);
    }
    const icon = await app.locator('.icon-btn:not(.surface-close)').evaluate(hitBox);
    expect(icon.width, 'the slop grows vertically only').toBeCloseTo(icon.faceWidth, 0);
    for (const selector of ['.surface-back', '.surface-close', '.list-row-add-card']) {
      expect(await app.locator(selector).evaluate(el => el.getBoundingClientRect().height), selector).toBeLessThan(36);
    }
  }
  await app.evaluate(() => (window as unknown as { fruit: { setValue(value: string): void } }).fruit.setValue('banana'));
  const text = app.locator('#fruit .dropdown-sizer > :first-child');
  await expect(text).toHaveCSS('text-overflow', 'ellipsis');
  expect(await text.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
  expect((await app.locator('#fruit').boundingBox())!.width).toBeLessThanOrEqual((await app.locator('#programmatic').boundingBox())!.width);
});

test('shared action buttons honor the native hidden attribute', async ({ page }) => {
  const app = await openApp(page);
  const action = app.locator('#controls .action-btn');
  await expect(action).toBeVisible();
  await action.evaluate((button: HTMLButtonElement) => { button.hidden = true; });
  await expect(action).toBeHidden();
  await action.evaluate((button: HTMLButtonElement) => { button.hidden = false; });
  await expect(action).toBeVisible();
});

test('Disclosure rolls while keeping app DOM mounted and snaps with reduced motion', async ({ page }) => {
  const app = await openApp(page);
  const trigger = app.getByRole('button', { name: 'Details' });
  const panel = app.locator('.disclosure');
  await expect(panel).toBeHidden();
  const rolling = await trigger.evaluate(async el => {
    document.documentElement.setAttribute('data-motion', 'full');
    el.scrollIntoView({ block: 'center' });
    (el as HTMLButtonElement).click();
    await Promise.resolve();
    return (el.parentElement?.querySelector('.disclosure')?.getAnimations().length ?? 0) > 0;
  });
  expect(rolling).toBe(true);
  await expect(trigger).toHaveAttribute('aria-expanded', 'true');
  await expect(panel).not.toHaveClass(/is-rolling/);
  await panel.locator('input').fill('preserve me');
  await panel.locator('input').focus();
  await app.evaluate(() => {
    document.documentElement.setAttribute('data-motion', 'reduce');
    (window as unknown as { disclosure: { setOpen(open: boolean): void } }).disclosure.setOpen(false);
  });
  await expect(panel).toBeHidden();
  await panel.evaluate(el => { el.style.cssText = 'display: grid; gap: 0.25rem'; });
  await expect(panel).toBeHidden();
  await expect(panel.locator('input')).toHaveCount(1);
  await expect(trigger).toBeFocused();
  await expect(panel).not.toHaveClass(/is-rolling/);
  await trigger.press('Enter');
  await expect(panel).toHaveCSS('display', 'grid');
  await expect(panel.locator('input')).toHaveValue('preserve me');
  await expect(panel).not.toHaveClass(/is-rolling/);
});
