import { expect, piRow, setPiOverride, test } from './pi-fixture';
import {
  navigateToApp, newThread, openSettingsView, openThreadDrawer, pickComposeDestination,
  pickDropdownOption, sendFollowUp, sendMessageCapturingThreadId,
} from './helpers';

test('Pi runs a Gemini turn, uses the permission and question cards, and fails after removal', async ({ page, request }) => {
  test.setTimeout(180_000);
  const grants = '/api/v1/cc-allowed-tools';
  const snapshot = await request.get(grants);
  expect(snapshot.ok()).toBeTruthy();
  const { contents } = await snapshot.json();
  const preferences = await request.get('/api/v1/preferences');
  expect(preferences.ok()).toBeTruthy();
  const defaultAgent = (await preferences.json()).preferences.coding_agent_default;
  const agentPreference = '/api/v1/preferences?key=coding_agent_default';
  let threadId: string | undefined;
  try {
    expect((await request.put(grants, { data: { contents: '' } })).ok()).toBeTruthy();
    await navigateToApp(page);
    await openSettingsView(page, 'coding-agents');
    await setPiOverride(piRow(page));
    await newThread(page);
    await pickComposeDestination(page);
    await pickDropdownOption(page, '.compose-coding-agent-chip', 'Pi');
    await page.getByRole('button', { name: /Choose model and effort|Model and effort:.*Choose another/ }).click();
    await page.locator('.control-item:visible', { hasText: /Gemini 4.* · / }).first().click();

    const reply = page.locator('.response-content:visible');
    threadId = await sendMessageCapturingThreadId(page, '[pi:text]');
    await expect(reply.getByText('Pi says hello.', { exact: true })).toBeVisible({ timeout: 45_000 });

    await sendFollowUp(page, '[pi:bash]');
    const permission = page.locator('.permission-body:visible');
    await expect(permission).toContainText('echo ran > marker.txt', { timeout: 30_000 });
    await permission.getByRole('button', { name: 'Allow once', exact: true }).click();
    await expect(reply.getByText('Pi finished.', { exact: true })).toBeVisible({ timeout: 30_000 });
    await expect.poll(async () => {
      const response = await request.get(`/api/v1/threads/${threadId}/events?include_context=true`);
      if (!response.ok()) return false;
      const body = await response.json();
      const events = Array.isArray(body) ? body : body.events ?? [];
      return events.some((event: { event_type?: string; payload?: { name?: string; result?: string } }) =>
        event.event_type === 'CodingAgentToolResult' && event.payload?.name === 'Bash' && event.payload.result === '');
    }).toBe(true);

    await sendFollowUp(page, '[pi:question]');
    const question = page.locator('.question-body:visible').filter({ hasText: 'Which option?' });
    await question.getByRole('button', { name: 'Second', exact: true }).click({ timeout: 30_000 });
    await expect(reply.getByText(/Second/)).toBeVisible({ timeout: 30_000 });

    await sendFollowUp(page, '[pi:fail]');
    await expect(page.getByText(/Pi scripted failure/).first()).toBeVisible({ timeout: 30_000 });

    await openSettingsView(page, 'coding-agents');
    const row = piRow(page);
    const override = row.getByRole('button', { name: 'Use my own pi binary' });
    if (await override.getAttribute('aria-expanded') === 'false') await override.click();
    await row.getByRole('button', { name: 'Clear', exact: true }).click();
    await expect(row.getByRole('status')).toContainText('Not installed');

    await newThread(page);
    await pickComposeDestination(page);
    await page.locator('.compose-coding-agent-chip .dropdown-trigger:visible').click();
    const options = page.locator('.dropdown-menu:visible .dropdown-option');
    await expect(options.getByText('Claude Code', { exact: true })).toBeVisible();
    await expect(options.getByText('Pi', { exact: true })).toHaveCount(0);
    await page.keyboard.press('Escape');

    await openThreadDrawer(page);
    await page.locator(`[data-thread-nav="${threadId}"]:visible`).first().click();
    await expect(reply.getByText('Pi says hello.', { exact: true })).toBeVisible();
    expect((await request.post(`/api/v1/threads/${threadId}/continue`)).ok()).toBeTruthy();
    await page.getByRole('button', { name: 'Open Pi settings', exact: true }).click({ timeout: 30_000 });
    await expect(piRow(page).getByRole('status')).toContainText('Not installed');
  } finally {
    try {
      if (threadId) expect((await request.delete(`/api/v1/threads/${threadId}`)).ok()).toBeTruthy();
    } finally {
      const restored = await Promise.all([
        request.put(grants, { data: { contents } }),
        defaultAgent === undefined
          ? request.delete(agentPreference)
          : request.put(agentPreference, { data: { value: defaultAgent } }),
      ]);
      for (const response of restored) expect(response.ok()).toBeTruthy();
    }
  }
});
