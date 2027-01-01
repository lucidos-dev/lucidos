import { mkdir, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { WORKSPACE } from './db-helpers';
import { test, expect } from './fixtures';
import {
  apiRequest, assertHealthy, focusedThreadId, navigateToApp, newThread,
  sendMessage, uniqueMessage, USER_MSG_SELECTOR, waitForVisibleInput,
} from './helpers';

const PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
  'base64',
);

test('a live hook start keeps its message and shared card through reload and cancel', async ({ page }) => {
  await assertHealthy(page);
  await navigateToApp(page);
  await newThread(page);

  const text = uniqueMessage('hook-park');
  const slug = text.toLowerCase().replace(/[^a-z0-9-]+/g, '-');
  const path = `/api/v1/hooks/${slug}`;
  const api = apiRequest(page);
  expect(basename(WORKSPACE)).toMatch(/^e2e-/);
  const hookDir = join(WORKSPACE, 'data', 'hooks', slug);
  try {
    await mkdir(hookDir, { recursive: true });
    for (const [file, contents] of [
      ['hook.toml', `name = "Choose a team"\nevent_type = "MessageReceived"\ncondition = { first_message = true, text = ${JSON.stringify(text)} }\nscript = "check.py"\n[arguments.team]\nlabel = "Which team?"\n`],
      ['check.py', 'print(\'{"answer":"needs-input","argument":"team","choices":[{"value":"support","label":"Support"}]}\')\n'],
    ]) {
      await writeFile(join(hookDir, file), contents);
    }
    const armed = await api.post(`${path}/arm`, { data: {} });
    expect(armed.ok(), await armed.text()).toBe(true);

    await page.locator('.prompt-input-container input[type="file"][accept^="image/*"]').first()
      .setInputFiles({ name: 'evidence.png', mimeType: 'image/png', buffer: PNG });
    await expect(page.locator('.image-preview-item:visible')).toHaveCount(1);
    await sendMessage(page, text);

    const card = page.locator('.question-body:visible').filter({ hasText: 'Which team?' });
    const starter = page.locator(`${USER_MSG_SELECTOR}:visible`).filter({ hasText: text });
    const attachment = starter.locator('.user-image-thumb');
    await expect(card.getByRole('button', { name: 'Support' })).toBeVisible();
    await expect(starter).toHaveCount(1);
    await expect(attachment).toBeVisible();
    const threadId = await focusedThreadId(page);

    await page.reload();
    await expect(card.getByRole('button', { name: 'Support' })).toBeVisible();
    await expect(starter).toHaveCount(1);
    await expect(attachment).toBeVisible();
    await card.getByRole('button', { name: 'Answer: Cancel', exact: true }).click();

    await expect.poll(async () => {
      const response = await page.request.get(`/api/v1/threads/${threadId}/events`);
      const body = await response.json();
      const events: Array<{ type?: string; event_type?: string }> = Array.isArray(body) ? body : body.events;
      return events?.map(event => event.event_type ?? event.type);
    }).toContain('ResponseFailed');
    await expect(starter).toHaveCount(1);
    await expect(attachment).toBeVisible();
    await expect(await waitForVisibleInput(page)).not.toHaveValue(text);
  } finally {
    const removed = await api.delete(path, { data: {} });
    expect([200, 404]).toContain(removed.status());
  }
});
