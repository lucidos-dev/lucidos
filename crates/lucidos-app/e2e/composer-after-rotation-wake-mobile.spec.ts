import { test, expect, type Page } from './fixtures';
import { assertHealthy, navigateToApp, waitForVisibleInput } from './helpers';

const PHONE = { width: 402, height: 874 };
const KEYBOARD_PX = 396;
const KEYBOARD_BAND_STORAGE_KEY = 'lucidos-keyboard-band';

async function pinScreenThroughResize(page: Page): Promise<void> {
  await page.addInitScript(({ width, height }) => {
    Object.defineProperty(Screen.prototype, 'width', { get: () => width });
    Object.defineProperty(Screen.prototype, 'height', { get: () => height });
  }, PHONE);
}

test.describe('Composer after a wake iOS measured half-turned', () => {
  test.use({
    viewport: PHONE,
    screen: PHONE,
    userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.3.1 Mobile/15E148 Safari/604.1',
  });

  test('stays above the keys on every open, draft intact', async ({ page }) => {
    await assertHealthy(page);
    await page.addInitScript(([key, px]) => {
      localStorage.setItem(key as string, JSON.stringify({ portrait: px }));
    }, [KEYBOARD_BAND_STORAGE_KEY, KEYBOARD_PX] as const);
    await pinScreenThroughResize(page);
    await navigateToApp(page);
    const input = await waitForVisibleInput(page);
    await input.fill('half a thought');
    await input.blur();

    await page.setViewportSize({ width: PHONE.width, height: PHONE.width });
    await expect.poll(() => page.evaluate(() => document.documentElement.style.getPropertyValue('--app-height')))
      .toBe(`${PHONE.width}px`);
    await page.setViewportSize(PHONE);

    const composerBottom = () => input.evaluate((el) => el.closest('.prompt-area')!.getBoundingClientRect().bottom);
    await expect.poll(composerBottom).toBeGreaterThan(PHONE.height - KEYBOARD_PX);
    for (let open = 1; open <= 3; open += 1) {
      await input.focus();
      await expect.poll(composerBottom, { message: `open ${open}` })
        .toBeLessThanOrEqual(PHONE.height - KEYBOARD_PX + 0.5);
      await input.blur();
      await expect.poll(composerBottom, { message: `close ${open}` })
        .toBeGreaterThan(PHONE.height - KEYBOARD_PX);
    }
    await expect(input).toHaveValue('half a thought');
  });
});
