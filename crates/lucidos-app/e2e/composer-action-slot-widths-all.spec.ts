import { test, expect, Page } from './fixtures';
import {
  assertHealthy, navigateToApp, waitForModelDiscovery, ensureOnThreadPane, uniqueMessage, waitForVisibleInput, isMobileViewport,
  hideDashboardRail, setDevicePreference,
} from './helpers';
import { createCCThreadWithChange, cleanupCCThread } from './db-helpers';


interface SlotReading {
  slot: { left: number; right: number; width: number; height: number };
  picker: { right: number; width: number } | null;
  clipped: string[];
}

async function readSlot(page: Page): Promise<SlotReading | null> {
  return page.evaluate(() => {
    const row = Array.from(document.querySelectorAll<HTMLElement>('.prompt-actions-row'))
      .find((r) => r.getBoundingClientRect().width > 0);
    const slot = row?.querySelector<HTMLElement>('.prompt-actions-right > :last-child');
    const picker = row?.querySelector<HTMLElement>('.rung-control');
    if (!slot || picker?.hasAttribute('data-pending')) return null;
    const s = slot.getBoundingClientRect();
    const p = picker?.getBoundingClientRect();
    const labels = Array.from(slot.querySelectorAll<HTMLElement>('.action-slot-label'))
      .filter((l) => getComputedStyle(l).position !== 'absolute');
    return {
      slot: { left: s.left, right: s.right, width: s.width, height: s.height },
      picker: p ? { right: p.right, width: p.width } : null,
      clipped: labels.filter((l) => l.scrollWidth > l.clientWidth + 0.5).map((l) => l.textContent ?? ''),
    };
  });
}

async function settled(page: Page, label: string, ready: () => Promise<boolean>): Promise<SlotReading> {
  let previous: string | null = null;
  await expect.poll(async () => {
    if (!(await ready())) return false;
    const reading = await readSlot(page);
    if (!reading) return false;
    const signature = JSON.stringify(reading);
    const same = signature === previous;
    previous = signature;
    return same;
  }, { timeout: 15_000, message: `${label}: the row never settled` }).toBe(true);
  return (await readSlot(page))!;
}

const row = (page: Page) => page.locator('.prompt-actions-row:visible');

test.describe('The composer row keeps its widths', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
  });

  test('the picker keeps its width while its skeleton waits out the minimum visible time', async ({ page }) => {
    const suffix = uniqueMessage('slotheld').replace(/[^a-z0-9-]/g, '');
    const { threadId, changeId, branch, file } = createCCThreadWithChange(
      'E2E Slot Held', suffix, { requiresRestart: true },
    );
    try {
      await waitForModelDiscovery(page);
      await page.addInitScript((tid: string) => {
        localStorage.setItem('lucidos-focused-thread', tid);
        const skeletonUp = () => !!document.querySelector('.rung-label-fade .loading-fade-skeleton');
        const waiters: (() => void)[] = [];
        const realFetch = window.fetch.bind(window);
        let codingAgentPickerMounted = false;
        window.fetch = async (input, init) => {
          const url = new URL(input instanceof Request ? input.url : String(input), location.href);
          const isCommands = url.pathname.endsWith('/api/v1/claude-code/commands');
          if (isCommands && url.searchParams.get('thread_id') === tid) codingAgentPickerMounted = true;
          const response = await realFetch(input, init);
          if (!isCommands) return response;
          const body = await response.clone().text();
          if (!skeletonUp()) await new Promise<void>((resolve) => { waiters.push(resolve); });
          return new Response(body, response);
        };
        const samples: { width: number; pending: boolean; held: boolean; text: string }[] = [];
        (window as unknown as { __rungSamples: typeof samples }).__rungSamples = samples;
        const sample = () => {
          if (skeletonUp()) waiters.splice(0).forEach((resolve) => resolve());
          if (!codingAgentPickerMounted) return;
          const picker = Array.from(document.querySelectorAll<HTMLElement>('.rung-control'))
            .find((el) => el.getBoundingClientRect().width > 0);
          if (!picker) return;
          samples.push({
            width: picker.getBoundingClientRect().width,
            pending: picker.hasAttribute('data-pending'),
            held: !!picker.querySelector('.rung-label-fade.loading-fade-held'),
            text: `${picker.textContent}|sizers=${picker.querySelectorAll('.rung-sizer').length}${document.querySelector('[data-composer-compact]') ? '|compact' : ''}`,
          });
        };
        new MutationObserver(sample).observe(document, { subtree: true, childList: true, attributes: true });
      }, threadId);
      if (!isMobileViewport(page)) await page.setViewportSize({ width: 2600, height: 1000 });
      await hideDashboardRail(page);
      await navigateToApp(page);
      await ensureOnThreadPane(page);
      await expect(page.locator('.rung-control:visible[data-pending]')).toHaveCount(0, { timeout: 15_000 });
      await expect(page.locator('.rung-label-fade .loading-fade-skeleton')).toHaveCount(0, { timeout: 15_000 });

      const samples = await page.evaluate(() => (window as unknown as {
        __rungSamples: { width: number; pending: boolean; held: boolean; text: string }[];
      }).__rungSamples);
      const describe = (list: typeof samples) => list
        .filter((s, i) => i === 0 || JSON.stringify(s) !== JSON.stringify(list[i - 1]))
        .map((s) => `${s.width}${s.pending ? ' pending' : ''}${s.held ? ' held' : ''} [${s.text}]`).join(' -> ');
      const firstHeld = samples.findIndex((s) => !s.pending && s.held);
      expect(firstHeld, `the skeleton never waited out its minimum: ${describe(samples)}`).toBeGreaterThanOrEqual(0);
      const loaded = samples.slice(firstHeld).filter((s) => !s.pending);
      expect(loaded.some((s) => !s.held), 'no sample of the picker after its skeleton cleared').toBe(true);
      const widths = loaded.map((s) => s.width);
      const steps = describe(loaded);
      expect(Math.max(...widths) - Math.min(...widths), `the picker changed width once its label loaded: ${steps}`).toBeLessThan(0.5);
    } finally {
      cleanupCCThread(threadId, changeId, branch, file);
    }
  });

  for (const scale of [100, 112.5, 137.5]) {
    test(`the action slot and the picker hold still from Apply to Send at ui-scale ${scale}`, async ({ page }) => {
      const suffix = uniqueMessage('slotwidth').replace(/[^a-z0-9-]/g, '');
      const { threadId, changeId, branch, file } = createCCThreadWithChange(
        'E2E Slot Width', suffix, { requiresRestart: true },
      );
      try {
        await waitForModelDiscovery(page);
        await page.addInitScript((tid: string) => {
          localStorage.setItem('lucidos-focused-thread', tid);
        }, threadId);
        if (!isMobileViewport(page)) await page.setViewportSize({ width: 2600, height: 1000 });
        await hideDashboardRail(page);
        await navigateToApp(page);
        await ensureOnThreadPane(page);
        await expect(page.locator('.thread-action-buttons:visible')).toBeVisible({ timeout: 15_000 });
        await setDevicePreference(page, 'ui-scale', String(scale));
        await expect.poll(() => page.evaluate(() => document.documentElement.style.getPropertyValue('--user-ui-scale')))
          .toBe(`${scale}%`);

        const apply = await settled(page, 'Apply', async () => (await row(page).locator('.split-button').count()) > 0);
        await (await waitForVisibleInput(page)).fill('x');
        const send = await settled(page, 'Send', async () => (await row(page).locator('.send-cancel-morph').count()) > 0);

        expect(send.slot.width, 'the action slot changed width from Apply to Send').toBeCloseTo(apply.slot.width, 0);
        expect(send.slot.right, 'the action slot moved').toBeCloseTo(apply.slot.right, 0);
        expect(!!send.picker, 'the picker folded or unfolded from Apply to Send').toBe(!!apply.picker);
        if (apply.picker && send.picker) {
          expect(send.picker.width, 'the picker changed width').toBeCloseTo(apply.picker.width, 0);
          expect(send.picker.right, 'the picker moved').toBeCloseTo(apply.picker.right, 0);
        }
        expect([...apply.clipped, ...send.clipped], 'a face word is clipped').toEqual([]);

        if (isMobileViewport(page)) {
          expect(Math.abs(apply.slot.width - apply.slot.height)).toBeLessThan(1);
        } else {
          expect(apply.slot.width, 'the desktop slot is a pill, not a circle').toBeGreaterThan(apply.slot.height * 2);
        }
      } finally {
        cleanupCCThread(threadId, changeId, branch, file);
        await setDevicePreference(page, 'ui-scale', '100');
      }
    });
  }
});
