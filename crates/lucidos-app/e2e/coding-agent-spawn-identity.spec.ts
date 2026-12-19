import { randomUUID } from 'node:crypto';
import { expect, test } from './fixtures';
import { navigateToApp, openThreadDrawer } from './helpers';
import { makeThreadAggregate } from '../src/store/actions/threads-test-helpers';

declare global {
  interface Window {
    deliverSpawnFrame?: (frame: unknown) => void;
  }
}

for (const [codingAgent, label] of [['pi', 'Pi'], ['codex', 'Codex']] as const) {
  test(`a ${label} spawn has its own drawer mark and first response header`, async ({ page }) => {
    const threadId = randomUUID();
    const title = `Start a ${label} thread`;
    const created = new Date().toISOString();

    await page.addInitScript(() => {
      Object.defineProperty(window, 'SharedWorker', { value: undefined });
      window.EventSource = class extends EventSource {
        constructor(url: string | URL, options?: EventSourceInit) {
          super(url, options);
          if (new URL(url, location.href).pathname.endsWith('/api/v1/events')) {
            window.deliverSpawnFrame = (frame) => this.dispatchEvent(new MessageEvent('message', {
              data: JSON.stringify(frame),
            }));
          }
        }
      };
    });

    const aggregate = makeThreadAggregate(threadId, {
      title,
      channel: 'claude_code',
      initiator: 'system',
      createdAt: created,
      lastActivity: created,
      status: 'running',
      summaryVersion: 1,
      hasResponse: false,
    });
    const message = { type: 'MessageReceived', text: title, channel: 'claude_code', mode: 'agent' };
    await page.route((url) => url.pathname.endsWith(`/threads/${threadId}/events`), (route) =>
      route.fulfill({ json: { events: [], currentAggregate: aggregate } }));

    await navigateToApp(page);
    await expect(page.locator('html')).toHaveAttribute('data-lucidos-event-stream', 'connected');
    await openThreadDrawer(page);
    await page.evaluate((data) => window.deliverSpawnFrame!({ type: 'ThreadEvent', data }), {
      thread_id: threadId,
      event: { type: 'CodingAgentThreadSpawned', cc_thread_id: threadId, title, coding_agent: codingAgent },
      created,
    });
    const row = page.locator(`[data-thread-nav="${threadId}"]:visible`).first();
    await expect(row.getByRole('img', { name: label, exact: true })).toBeVisible();

    await page.evaluate((data) => window.deliverSpawnFrame!({ type: 'ThreadEvent', data }), {
      thread_id: threadId,
      seq: 1,
      event_id: randomUUID(),
      event: message,
      created,
      aggregate,
    });
    await row.click();
    const header = page.locator('.response-header:visible').first();
    await expect(header.locator('.response-executor-label')).toHaveText(label);
    await expect(header.locator(`.response-executor-icon .${codingAgent}-icon`)).toBeVisible();
    await expect(header).toContainText('Requesting');
  });
}
