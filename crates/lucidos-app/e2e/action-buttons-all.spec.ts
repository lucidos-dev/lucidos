import { test, expect } from '@playwright/test';
import { readFileSync } from 'node:fs';

const css = ['global/base', 'global/shared-components', 'global/surface', 'panels/coding-agent-updates', 'chat/input-messages', 'components', 'skills', 'mobile']
  .map(name => readFileSync(new URL(`../src/styles/${name}.css`, import.meta.url), 'utf8')).join('\n');

test('Updates gives short labels room and wraps long actions inside the header', async ({ page }) => {
  await page.setContent(`<meta name="viewport" content="width=device-width"><style>${css}</style>
    <div class="surface coding-agent-updates-popover">
      <div class="surface-head"><div class="surface-title">Updates</div>
      <div class="surface-actions">
        <button class="action-btn action-btn-secondary">Skip</button>
        <button class="action-btn action-btn-confirm">Update</button>
      </div></div></div>`);
  const header = page.locator('.surface-head');
  for (const width of [1024, 320]) {
    await page.setViewportSize({ width, height: 800 });
    for (const scale of [100, 137.5, 200]) {
      await header.evaluate((el, size) => document.documentElement.style.fontSize = size, scale + '%');
      for (const label of ['Update', 'Alle Aktualisierungen installieren', 'W'.repeat(36)]) {
        const lines = await header.locator('.action-btn-confirm').evaluate((el, text) => {
          el.textContent = text;
          const range = document.createRange();
          range.selectNodeContents(el);
          return Array.from(range.getClientRects(), rect => rect.width - el.clientWidth);
        }, label);
        expect(Math.max(...lines)).toBeLessThanOrEqual(1);
        expect(await header.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
        if (label === 'Update') {
          expect(lines).toHaveLength(1);
          const [skip, confirm] = await header.locator('button').evaluateAll(els => els.map(el => el.offsetTop));
          if (width > 320) expect(confirm).toBe(skip);
        } else if (width === 320 && scale === 200) expect(lines.length).toBeGreaterThan(1);
      }
    }
  }
});

test('a link drawn as an action button centres its label like a button', async ({ page }) => {
  await page.setContent(`<meta name="viewport" content="width=device-width"><style>${css}</style>
    <div class="control-preview-row">
      <a class="action-btn" href="#">Open</a>
      <button class="action-btn action-btn-danger">Stop</button>
      <a class="action-btn" href="#" hidden>Hidden</a>
    </div>`);
  const offsets = await page.locator('.action-btn:not([hidden])').evaluateAll(els => els.map(el => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const label = range.getBoundingClientRect();
    const box = el.getBoundingClientRect();
    return (label.top + label.bottom - box.top - box.bottom) / 2;
  }));
  expect(offsets).toHaveLength(2);
  for (const offset of offsets) expect(Math.abs(offset)).toBeLessThan(1);
  await expect(page.locator('a[hidden]')).toBeHidden();
});

test('Remove stays centred at Add event height beside a taller field', async ({ page }) => {
  await page.setContent(`<meta name="viewport" content="width=device-width"><style>${css}</style>
    <div class="removable-input-row"><div class="dropdown" style="height:3rem"></div>
      <button class="action-btn action-btn-danger">Remove</button></div>
    <div class="removable-input-row"><button class="action-btn">Add event</button></div>`);
  const [remove, add] = await page.locator('button').evaluateAll(els => els.map(el => el.getBoundingClientRect()));
  expect(remove.height).toBe(add.height);
  expect(Math.abs(remove.top + remove.bottom - add.top)).toBeLessThan(1);
});

test('a long file path leaves room for the preview and close button in both orientations', async ({ page }) => {
  await page.setContent(`<meta name="viewport" content="width=device-width"><style>${css}
    :root { --user-ui-scale: 200%; --safe-area-top: 0px; --safe-area-bottom: 0px; }</style>
    <div class="surface file-preview-modal">
      <div class="surface-head">
        <div class="surface-title"><span class="file-preview-modal-name">notes.md</span>
          <span class="file-preview-modal-detail">documents/example/project/notes.md</span></div>
        <div class="surface-actions"><button class="icon-btn"><svg></svg></button><button class="icon-btn"><svg></svg></button>
          <button class="accent-link">Open in Files</button></div>
        <button class="icon-btn surface-close"><svg></svg></button>
      </div>
      <div class="file-preview-modal-body">Document content</div>
    </div>`);
  for (const width of [640, 320, 375, 390]) {
    await page.setViewportSize({ width, height: width === 640 ? 320 : 800 });
    const title = await page.locator('.surface-title').boundingBox();
    const close = await page.locator('.surface-close').boundingBox();
    expect(close!.x + close!.width).toBeLessThanOrEqual(width);
    expect(title!.width).toBeGreaterThan(0);
    expect(close!.y).toBeLessThan(title!.y + title!.height);
    await expect(page.locator('.file-preview-modal-body')).toBeVisible({ timeout: 1000 });
  }
});
