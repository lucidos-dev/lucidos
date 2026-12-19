import { test, expect, type Page } from './fixtures';
import { randomUUID } from 'crypto';
import { apiRequest, assertHealthy, navigateToApp } from './helpers';
import { clearAllThreads, projectOpenCard, psql } from './db-helpers';

const REASON = 'The selected model is no longer served by its provider.';
const SUGGESTION = { model: 'gemini-4-carbon', provider: 'vertex' };

function seedParkedTriggerRun(title: string, ageSecs: number): { threadId: string; toolUseId: string } {
  const threadId = randomUUID();
  const toolUseId = `tu-${threadId.slice(0, 8)}`;
  const at = new Date(Date.now() - ageSecs * 1000).toISOString();
  const row = (type: string, payload: unknown) =>
    `INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id) VALUES ('${randomUUID()}', '${type}', '${JSON.stringify(payload).replace(/'/g, "''")}'::jsonb, '${at}', 'thread', '${threadId}', '${threadId}')`;
  psql([
    `INSERT INTO thread_summaries (thread_id, title, source, last_activity, message_count, is_saved, has_response, status, archive_state, state, is_coding_agent, active_children_count, total_children_count, coding_agent_change_state, coding_agent_is_external_repo) VALUES ('${threadId}', '${title}', 'trigger', '${at}', 1, false, true, 'waiting_for_user_answer', 'inbox', 'active', false, 0, 0, 'none', false)`,
    row('MessageReceived', { text: `Run ${title}`, channel: 'trigger' }),
    projectOpenCard(row('UserQuestionAsked', {
      tool_use_id: toolUseId,
      channel: 'trigger',
      question: `May ${title} run make deploy?`,
      multi_select: false,
      options: [{ id: 'once', label: 'Allow once' }],
      permission_request: {
        action: 'run-batch',
        judge_failure: { reason: REASON, permanent: true, suggestion: SUGGESTION },
        choices: { once: { kind: 'grant', lifetime: 'once', holder: { kind: 'thread', thread_id: threadId } } },
      },
    })),
  ].join(';\n'));
  return { threadId, toolUseId };
}

function card(page: Page, toolUseId: string) {
  return page.locator(`.permission-body[data-request-id="${toolUseId}"]:visible`);
}

function closeCard(threadId: string): void {
  psql(`UPDATE thread_summaries SET open_cards = '[]'::jsonb WHERE thread_id = '${threadId}'`);
}

async function tapJudgeFailingNotification(page: Page): Promise<void> {
  const posted = await apiRequest(page).post('/api/v1/notifications', {
    headers: { 'content-type': 'application/json' },
    data: { title: 'Command judge is not answering', message: 'Tap to review.' },
  });
  expect(posted.ok(), `POST /api/v1/notifications -> ${posted.status()}`).toBeTruthy();
  const { notification_id } = (await posted.json()) as { notification_id: string };
  const tap = encodeURIComponent(JSON.stringify({ kind: 'judge-gate' }));
  await page.evaluate(({ id, tap }) => {
    window.location.hash = `#notification=${id}&tap=${tap}`;
  }, { id: notification_id, tap });
}

test.describe('A trigger run parked on a failed command judge', () => {
  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
    clearAllThreads();
  });

  test('the notification tap opens the oldest card still waiting, then the judge setting', async ({ page }) => {
    const older = seedParkedTriggerRun('Nightly export', 120);
    const newer = seedParkedTriggerRun('Weekly report', 60);
    await navigateToApp(page);

    await tapJudgeFailingNotification(page);
    const first = card(page, older.toolUseId);
    await expect(first).toBeVisible({ timeout: 10_000 });
    await expect(first.locator('.judge-fail-notice p')).toHaveText(REASON);

    closeCard(older.threadId);
    await tapJudgeFailingNotification(page);
    await expect(card(page, newer.toolUseId)).toBeVisible({ timeout: 10_000 });

    closeCard(newer.threadId);
    await tapJudgeFailingNotification(page);
    await expect(page.locator('[data-search-anchor="models:command-judge"]:visible')).toBeVisible({ timeout: 10_000 });
  });

  test('a stale Switch judge offer leaves the card waiting and hides the button', async ({ page }) => {
    const run = seedParkedTriggerRun('Nightly export', 60);
    let switches = 0;
    await page.route('**/api/v1/command-judge', async (route) => {
      switches += 1;
      await route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'gemini-4-carbon is no longer routed through Vertex AI', offer: null }),
      });
    });
    await navigateToApp(page);
    await tapJudgeFailingNotification(page);

    const parked = card(page, run.toolUseId);
    const switchButton = parked.locator('.judge-fail-notice-actions .judge-switch-btn');
    await expect(switchButton).toHaveText(/^Switch judge to gemini-4-carbon \(/);
    await switchButton.click();
    await expect(switchButton).toHaveCount(0);
    expect(switches).toBe(1);
    await expect(parked).not.toHaveClass(/permission-body-answered/);
    await expect(parked.locator('.judge-fail-notice-actions button')).toHaveText('Change judge model');
  });
});
