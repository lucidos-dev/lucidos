import { test, expect } from './fixtures';
import { assertHealthy, navigateToApp, openSettingsView, waitForEventStream } from './helpers';

const PREFERRED_SCALE = '112.5%';

function holdScale(scale: string): string {
  const root = document.documentElement;
  root.style.setProperty('--user-ui-scale', scale);
  return getComputedStyle(root).fontSize;
}

test('Sandbox agents fits the permissions row at the preferred UI scale', async ({ page }) => {
  await assertHealthy(page);
  await navigateToApp(page);
  await waitForEventStream(page);
  await expect.poll(() => page.evaluate(holdScale, PREFERRED_SCALE)).toBe('18px');
  await openSettingsView(page, 'permissions');
  const row = page.locator('.settings-panel:visible [data-search-anchor="agent-sandbox:unsandboxed"]');
  await expect(row).toBeVisible();
  const toggle = row.getByRole('checkbox', { name: 'Sandbox agents' });
  await expect(toggle).toBeAttached();
  await row.scrollIntoViewIfNeeded();
  const label = row.locator('.settings-row-label');
  await expect(label).toHaveText('Sandbox agents');
  await expect.poll(() => row.evaluate((el, scale) => {
    const root = document.documentElement;
    root.style.setProperty('--user-ui-scale', scale);
    const label = el.querySelector('.settings-row-label')!.getBoundingClientRect();
    const control = el.querySelector('.toggle-switch')!.getBoundingClientRect();
    return {
      rootFontSize: getComputedStyle(root).fontSize,
      labelFits: label.right <= control.left,
      rowFits: el.getBoundingClientRect().right <= window.innerWidth,
    };
  }, PREFERRED_SCALE)).toEqual({ rootFontSize: '18px', labelFits: true, rowFits: true });
});
