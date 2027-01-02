import { randomUUID } from 'node:crypto';
import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { clearAllThreads, psql, seedThreadRow } from './db-helpers';
import { assertHealthy, navigateToApp, openThreadDrawer, patchBootstrap } from './helpers';

const CONTEXTS = ['Docs', 'North star navigation', 'Device enrollment support'];
const CHIP = '.thread-row-context';

type ChipGeometry = { width: number; lines: number; rowHeight: number; inlineWidth: string };
type LayoutObservation = {
    firstRangeTrialWidths: string[];
    maxWidths: string[];
    rem: number;
    firstFrame: ChipGeometry[];
    legacy: ChipGeometry[];
};

function seedChips(): void {
    const now = new Date().toISOString();
    psql(['\\set ON_ERROR_STOP on\nBEGIN', ...CONTEXTS.flatMap((name, index) => {
        const repo = randomUUID();
        const id = randomUUID();
        const isCurrent = index === 2;
        return [
            `INSERT INTO repo_names (id, name) VALUES ('${repo}', '${name}')`,
            seedThreadRow({ id, title: `Chip row ${index}`, now, archiveState: 'inbox', totalChildren: Number(isCurrent) }),
            `UPDATE thread_summaries SET source = 'coding_agent', is_coding_agent = true,
                coding_agent = 'pi', coding_agent_kind = 'external', cc_repo_id = '${repo}',
                is_saved = ${index === 0},
                hold = ${index === 1
                    ? `jsonb_build_object('reason', 'Fixture hold', 'root_thread_id', '${id}', 'placed_at', '${now}')`
                    : 'NULL'}
             WHERE thread_id = '${id}'`,
            ...(isCurrent ? [seedThreadRow({
                id: randomUUID(), title: 'Nested row', now, parentId: id, archiveState: 'inbox',
            })] : []),
        ];
    }), 'COMMIT'].join(';\n'));
}

function observeFirstLayout(page: Page): Promise<void> {
    return page.addInitScript(({ chip, contexts }) => {
        const original = Range.prototype.getClientRects;
        const chips = () => [...document.querySelectorAll<HTMLElement>(chip)]
            .filter(el => contexts.includes(el.textContent ?? ''));
        const asRange = (el: HTMLElement) => {
            const range = document.createRange();
            range.selectNodeContents(el);
            return range;
        };
        const geometry = (el: HTMLElement) => ({
            width: el.getBoundingClientRect().width,
            lines: original.call(asRange(el)).length,
            rowHeight: el.closest('.thread-row')!.getBoundingClientRect().height,
            inlineWidth: el.style.width,
        });
        const legacyFit = (el: HTMLElement) => {
            const style = getComputedStyle(el);
            const maxWidth = Number.parseFloat(style.maxWidth);
            el.style.width = `${maxWidth}px`;
            const rects = [...original.call(asRange(el))];
            if (rects.length <= 1) {
                el.style.width = '';
                return;
            }
            const scale = el.offsetWidth ? el.getBoundingClientRect().width / el.offsetWidth : 1;
            const chrome = [style.paddingLeft, style.paddingRight, style.borderLeftWidth, style.borderRightWidth]
                .reduce((sum, value) => sum + Number.parseFloat(value), 0);
            const rem = Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
            el.style.width = `${(Math.ceil(Math.max(...rects.map(rect => rect.width / scale))) + chrome + 1) / rem}rem`;
            if (original.call(asRange(el)).length > rects.length) el.style.width = '';
        };

        let trialWidths: string[] = [];
        Range.prototype.getClientRects = function () {
            const nodes = chips();
            if (nodes.length === contexts.length && nodes.some(el => el.contains(this.startContainer))) {
                trialWidths = nodes.map(el => el.style.width);
                Range.prototype.getClientRects = original;
            }
            return original.call(this);
        };

        const mounted = new MutationObserver(() => {
            const nodes = chips();
            if (nodes.length !== contexts.length) return;
            mounted.disconnect();
            queueMicrotask(() => {
                const firstRangeTrialWidths = trialWidths;
                Range.prototype.getClientRects = original;
                requestAnimationFrame(() => {
                    const maxWidths = nodes.map(el => getComputedStyle(el).maxWidth);
                    const firstFrame = nodes.map(geometry);
                    nodes.forEach(legacyFit);
                    const legacy = nodes.map(geometry);
                    nodes.forEach((el, index) => { el.style.width = firstFrame[index].inlineWidth; });
                    const rem = Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
                    Object.assign(window, { drawerLayoutObservation: { firstRangeTrialWidths, maxWidths, rem, firstFrame, legacy } });
                });
            });
        });
        mounted.observe(document, { childList: true, subtree: true });
    }, { chip: CHIP, contexts: CONTEXTS });
}

test.describe('Drawer context chips', () => {
    test.beforeEach(async ({ page }) => {
        await assertHealthy(page);
        clearAllThreads();
        seedChips();
    });

    for (const scale of [100, 125]) {
        test(`fits the mounted chips together before first paint at ${scale}% UI scale`, async ({ page }) => {
            await page.addInitScript(scale => localStorage.setItem('lucidos-ui-scale', String(scale)), scale);
            await patchBootstrap(page, ({ preferences }) => {
                if ('data' in preferences) preferences.data.preferences['ui-scale'] = String(scale);
            });
            await observeFirstLayout(page);
            await navigateToApp(page);
            await openThreadDrawer(page);
            await expect(page.locator(`.thread-drawer ${CHIP}`)).toHaveCount(CONTEXTS.length);
            await page.waitForFunction(() => 'drawerLayoutObservation' in window);
            const observed = await page.evaluate(() => (window as unknown as {
                drawerLayoutObservation: LayoutObservation;
            }).drawerLayoutObservation);

            expect(observed.rem).toBe(16 * scale / 100);
            expect(observed.firstFrame.some(chip => chip.lines === 1 && chip.inlineWidth === '')).toBe(true);
            expect(observed.firstFrame.some(chip => chip.lines > 1 && chip.inlineWidth.endsWith('rem'))).toBe(true);
            expect(observed.firstFrame).toEqual(observed.legacy);
            expect(observed.firstRangeTrialWidths).toEqual(observed.maxWidths);
        });
    }

    test('keeps Pinned, On hold and Current families reachable', async ({ page }) => {
        await navigateToApp(page);
        await openThreadDrawer(page);
        const section = (title: string) => page.locator('.thread-drawer .drawer-section')
            .filter({ has: page.getByText(title, { exact: true }) });
        for (const [index, title] of ['Pinned', 'On hold', 'Current'].entries()) {
            await expect(section(title).locator(CHIP)).toHaveText(CONTEXTS[index]);
        }

        const current = section('Current');
        const nested = current.getByText('Nested row', { exact: true });
        const toggle = current.locator('.family-disclosure');
        await expect(nested).toBeVisible();
        await toggle.click();
        await expect(nested).not.toBeVisible();
        await toggle.click();
        await expect(nested).toBeVisible();
    });
});
