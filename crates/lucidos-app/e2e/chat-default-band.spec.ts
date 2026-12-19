import { test, expect } from './fixtures';
import { assertHealthy, navigateToApp, newThread, patchBootstrap, pickComposeDestination } from './helpers';
import estimates from '../../lucidos-events/src/llm/rung_estimates.json' with { type: 'json' };

test.use({ serviceWorkers: 'block' });

test('the chat pill shows the shipped default band with unset preferences', async ({ page }) => {
  await assertHealthy(page);
  let skeletonSeen = false;
  let ladderHeld = false;
  await patchBootstrap(page, async snapshot => {
    if ('data' in snapshot.preferences) {
      delete snapshot.preferences.data.preferences.chat_model;
      delete snapshot.preferences.data.preferences.chat_reasoning_efforts;
    }
    if ('data' in snapshot.intelligence_ladder) {
      if (!ladderHeld) {
        ladderHeld = true;
        await page.locator('.rung-label-fade .loading-fade-skeleton').first()
          .waitFor({ state: 'attached', timeout: 10_000 })
          .then(() => { skeletonSeen = true; }, () => {});
      }
      const ladder = snapshot.intelligence_ladder.data;
      ladder.rungs = ladder.rungs.map(rung => ({
        ...rung,
        on: estimates.surfaces.chat.some(p => p.model === rung.model && p.effort === rung.effort && p.on),
      }));
    }
  });
  try {
    await navigateToApp(page);
    await newThread(page);
    await pickComposeDestination(page, 'Lucidos Agent');
    const pill = page.locator('.rung-control:visible');
    await expect(pill.locator('.loading-fade-content .rung-name')).toContainText('Opus 5.5');
    await expect(pill.locator('.rung-intelligence')).toHaveText('1.0×');
    expect(skeletonSeen, 'the ladder answered before the pill drew its skeleton').toBe(true);
    await pill.locator('.rung-trigger').click();
    await expect(page.locator('.control-option-current:visible')).toContainText('Opus 5.5 · medium');
  } finally {
    await page.unrouteAll({ behavior: 'ignoreErrors' });
  }
});
