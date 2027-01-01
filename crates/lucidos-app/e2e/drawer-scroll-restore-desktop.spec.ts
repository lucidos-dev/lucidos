import { test, expect } from './fixtures';
import { randomUUID } from 'crypto';
import type { Page } from '@playwright/test';
import { navigateToApp, assertHealthy } from './helpers';
import { psql, clearAllThreads, seedThreadRow } from './db-helpers';
import { INITIAL_ARCHIVE_SIZE } from '../src/store/archiveSignals';

const ARCHIVED_ROWS = INITIAL_ARCHIVE_SIZE + 150;

function archivedTitle(i: number, stamp: number): string {
    return `archived-${i}-${stamp}`;
}

function seedArchive(): number {
    const stamp = Date.now();
    const inserts: string[] = [];
    for (let i = 0; i < ARCHIVED_ROWS; i++) {
        const at = new Date(stamp - i * 60_000).toISOString();
        inserts.push(seedThreadRow({ id: randomUUID(), title: archivedTitle(i, stamp), now: at }));
    }
    psql(inserts.join(';\n'));
    return stamp;
}

function archivedIndex(title: string | null): number {
    return Number(title?.split('-')[1] ?? NaN);
}

function topRowTitle(page: Page): Promise<string | null> {
    return page.evaluate(() => {
        const list = document.querySelector('.thread-drawer-list');
        if (!list) return null;
        const listTop = list.getBoundingClientRect().top;
        const rows = [...document.querySelectorAll<HTMLElement>('.thread-drawer-list .thread-row')];
        const first = rows.find(row => row.getBoundingClientRect().top >= listTop);
        return first?.querySelector('.thread-row-title')?.textContent ?? null;
    });
}

test.describe('Drawer scroll position across a reload', () => {
    let stamp = 0;

    test.beforeEach(async ({ page, context }) => {
        await assertHealthy(page);
        await context.addInitScript(() => {
            localStorage.setItem('lucidos-thread-drawer-open', 'true');
            localStorage.removeItem('lucidos-drawer-collapsed');
            localStorage.removeItem('lucidos-drawer-grouping');
        });
        clearAllThreads();
        stamp = seedArchive();
    });

    test('lands back deep in Archive, past the rows a reload first loads', async ({ page }) => {
        await navigateToApp(page);
        const list = page.locator('.thread-drawer-list');
        const rows = page.locator('.thread-drawer-list .thread-row');
        await expect(rows.first()).toBeVisible();

        const oldest = archivedTitle(ARCHIVED_ROWS - 1, stamp);
        await expect.poll(() => list.evaluate((el, title) => {
            el.scrollTop = el.scrollHeight;
            return [...el.querySelectorAll('.thread-row-title')].some(row => row.textContent === title);
        }, oldest), { timeout: 30_000 }).toBe(true);

        await list.hover();
        await list.evaluate(el => { el.scrollTop = el.scrollHeight - el.clientHeight - 1200; });
        await page.mouse.wheel(0, 40);
        await expect.poll(() => page.evaluate(() => localStorage.getItem('lucidos-scroll-thread-drawer')))
            .not.toBeNull();
        await page.waitForTimeout(400);
        const saved = Number(await page.evaluate(() => localStorage.getItem('lucidos-scroll-thread-drawer')));
        const before = await topRowTitle(page);
        expect(archivedIndex(before), 'the parked row lies past the first Archive load').toBeGreaterThanOrEqual(INITIAL_ARCHIVE_SIZE);

        await page.reload({ waitUntil: 'load' });
        await expect(rows.first()).toBeVisible();

        await expect.poll(() => list.evaluate(el => Math.round(el.scrollTop)), { timeout: 20_000 })
            .toBeGreaterThan(saved - 3);
        expect(Math.abs(await list.evaluate(el => el.scrollTop) - saved)).toBeLessThanOrEqual(3);
        expect(await topRowTitle(page)).toBe(before);
    });
});
