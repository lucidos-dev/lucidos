import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { assertHealthy } from './helpers';
import { clearAllThreads } from './db-helpers';
import { seedCurrent, sweepList, openSeededList, type SeededCurrent } from './drawer-row-window-probe';

async function wedgeSweepInMicrotasks(page: Page, wedgeMs: number): Promise<void> {
    await page.evaluate((wedgeMs) => {
        const probe = (window as unknown as { __rowWindowProbe: { sweep(fraction: number): Promise<unknown> } }).__rowWindowProbe;
        const sweep = probe.sweep.bind(probe);
        probe.sweep = (fraction) => {
            const end = performance.now() + wedgeMs;
            const spinMicrotasks = () => { if (performance.now() < end) queueMicrotask(spinMicrotasks); };
            queueMicrotask(spinMicrotasks);
            return sweep(fraction);
        };
    }, wedgeMs);
}

let seeded: SeededCurrent;

test.use({ reducedMotion: 'reduce' });

test.describe('Drawer row window sweep guard', () => {
    test.beforeEach(async ({ page, context }) => {
        await assertHealthy(page);
        await context.addInitScript(() => localStorage.setItem('lucidos-thread-drawer-open', 'true'));
        clearAllThreads();
        seeded = seedCurrent(60);
    });

    test('a page that paints no frame fails the sweep with its state', async ({ page }) => {
        await openSeededList(page, seeded);
        await page.evaluate(() => { window.requestAnimationFrame = () => 0; });
        await expect(sweepList(page)).rejects.toThrow(/sweep: no frame in 5 s at scrollTop/);
    });

    test('the page keeps painting until the sweep starts', async ({ page }) => {
        await openSeededList(page, seeded);
        await wedgeSweepInMicrotasks(page, 12_000);
        await expect.poll(
            () => page.evaluate(() => new Promise<boolean>(resolve => requestAnimationFrame(() => resolve(true)))),
            { timeout: 2_000 },
        ).toBe(true);
    });

    test('a page wedged in a microtask loop fails the sweep with the stack that holds it', async ({ page }) => {
        await openSeededList(page, seeded);
        await wedgeSweepInMicrotasks(page, 12_000);
        const failure = await sweepList(page, 0.5, 2_000).then(() => null, (error: Error) => error.message);
        expect(failure).toMatch(/sweep: the page answered nothing for 2 s, so its main thread is wedged/);
        expect(failure).toMatch(/spinMicrotasks/);
    });
});
