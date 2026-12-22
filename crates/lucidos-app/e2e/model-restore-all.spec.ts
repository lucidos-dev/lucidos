import { test, expect } from './fixtures';
import { apiRequest, navigateToApp, openSettingsView } from './helpers';
import type { ModelInfo } from '../src/api/types';

test('review and retry a model restore without changing ladder membership', async ({ page }, info) => {
  const id = info.project.name === 'chromium' ? 'gpt-5.5-pro'
    : info.project.name === 'mobile' ? 'gpt-6-astra' : 'claude-opus-4-5@20251101';
  await navigateToApp(page);
  const api = apiRequest(page);
  const path = '/api/v1/models?id=' + encodeURIComponent(id);
  async function read(): Promise<ModelInfo> {
    const body = await (await page.request.get('/api/v1/models')).json();
    return body.models.find((m: ModelInfo) => m.id === id);
  }
  const original = await read();
  expect(original.restore).toBeUndefined();
  const wire = 'example-' + 'x'.repeat(96);
  try {
    const edit = await api.put(path, { data: { routes: [{ provider: 'github-copilot', id: wire }] } });
    expect((await edit.json()).success).toBe(true);
    const changed = await read();
    expect(changed.restore?.defaults.routes.map(r => r.provider)).toEqual(original.routes.map(r => r.provider));
    expect(changed.restore?.metered).toContain(id.startsWith('gpt') ? 'openai' : 'vertex');
    await openSettingsView(page, 'models');
    await page.getByRole('button', { name: /^Retired \(/ }).click();
    const row = page.locator('.model-manager-row').filter({ hasText: id });
    const show = row.getByRole('button', { name: 'Restore defaults' });
    await show.click();
    const panel = page.locator('.model-restore').filter({ hasText: wire });
    await expect(panel).toContainText('Default order');
    await expect(panel).toContainText('may charge');
    expect(await panel.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
    await panel.getByText('Cancel').click();
    await expect(panel).toBeHidden();
    expect((await read()).restore?.revision).toBe(changed.restore?.revision);
    await show.click();
    await page.route('**/api/v1/models?*', route => route.fulfill({
      json: { success: false, error: 'Could not save model' },
    }), { times: 1 });
    const save = panel.getByRole('button', { name: 'Restore defaults' });
    await save.click();
    await expect(page.getByText('Could not save model')).toBeVisible();
    await save.click();
    await expect(show).toBeHidden();
    const restored = await read();
    expect(restored.routes).toEqual(original.routes);
    expect(restored.on_chat_ladder).toBe(original.on_chat_ladder);
    expect(restored.successor).toBe(original.successor);
  } finally {
    const review = (await read()).restore;
    if (review) await api.put(path, { data: { restore_revision: review.revision } });
  }
});
