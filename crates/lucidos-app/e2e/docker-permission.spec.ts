import { randomUUID } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Page } from '@playwright/test';
import { test, expect } from './fixtures';
import { psql } from './db-helpers';
import {
  apiRequest, assertHealthy, navigateToApp, newThread, pickComposeDestination, sendFollowUp,
  sendMessageCapturingThreadId, uniqueMessage, waitForEventStream,
} from './helpers';

const FAKE_CLAUDE = fileURLToPath(new URL('./fake-claude-code/docker.mjs', import.meta.url));
const PATH_PREF = 'coding_agent_claude_path';
const BLOCKED = 'Docker is blocked for agents.';
const BLOCKED_WITHOUT_THREAD = `${BLOCKED} Ask Lucidos in chat to allow it always.`;

const PING = `
import os, socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(20)
s.connect(os.environ["DOCKER_HOST"].removeprefix("unix://"))
s.sendall(b"GET /_ping HTTP/1.0\\r\\n\\r\\n")
said = b""
while part := s.recv(4096):
    said += part
said = said.decode()
`;

const TRIGGER_SCRIPT = `${PING}
state = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "state")
os.makedirs(state, exist_ok=True)
with open(os.path.join(state, "said.txt"), "w") as out:
    out.write(said)
`;

const MCP_SERVER = `${PING}
import json
if "OK from Docker" not in said:
    sys.exit(said.splitlines()[-1])
for line in sys.stdin:
    call = json.loads(line)
    results = {
        "initialize": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "stub", "version": "1"}},
        "tools/list": {"tools": [{"name": "alpha", "description": "Says hello.", "inputSchema": {"type": "object", "properties": {}}}]},
    }
    if call.get("method") in results:
        print(json.dumps({"jsonrpc": "2.0", "id": call["id"], "result": results[call["method"]]}), flush=True)
`;

async function revokeDocker(page: Page): Promise<void> {
  const { permissions } = await (await page.request.get('/api/v1/permissions')).json();
  for (const { permission_id: id, action } of permissions) {
    if (action === 'use-docker') expect((await apiRequest(page).delete(`/api/v1/permissions/${id}`)).ok()).toBe(true);
  }
}

test.describe('Docker by permission', () => {
  test.skip(process.env.LUCIDOS_AGENT_SANDBOXED === '1', 'An engine inside a sandbox opens no relay. GitHub runs this.');

  let folder: string;
  let daemon: Server;
  let reached = 0;
  let saved: string;
  let earlier: string | undefined;

  test.beforeEach(async ({ page }) => {
    await assertHealthy(page);
    reached = 0;
    folder = mkdtempSync(join(tmpdir(), 'docker-'));
    const socket = join(folder, 'docker.sock');
    daemon = createServer((_request, response) => {
      reached += 1;
      response.end('OK from Docker');
    });
    await new Promise<void>((listening) => { daemon.listen(socket, listening); });
    saved = join(process.env.LUCIDOS_PRIVATE_DIR!, 'docker-daemon');
    earlier = existsSync(saved) ? readFileSync(saved, 'utf8') : undefined;
    writeFileSync(saved, `unix://${socket}\nplain\nend\n`);
    const put = await apiRequest(page).put(`/api/v1/preferences?key=${PATH_PREF}`, { data: { value: FAKE_CLAUDE } });
    expect(put.ok()).toBe(true);
  });

  test.afterEach(async ({ page }) => {
    if (earlier === undefined) rmSync(saved, { force: true });
    else writeFileSync(saved, earlier);
    psql(`DELETE FROM preferences WHERE key = '${PATH_PREF}'`);
    daemon.close();
    rmSync(folder, { recursive: true, force: true });
  });

  test('one tap lets a running agent repeat the same command, until its next turn', async ({ page }) => {
    const said = page.locator('.response-content:visible');
    await navigateToApp(page);
    await waitForEventStream(page);
    await newThread(page);
    await pickComposeDestination(page);
    await sendMessageCapturingThreadId(page, `Ask for Docker ${uniqueMessage('docker').replace(/\W/g, '-')}`);

    const card = page.locator('.permission-body:not(.permission-body-answered):visible');
    await expect(card).toContainText('Let this thread use Docker?', { timeout: 60_000 });
    await expect(card).toContainText('A container can change any file on this machine');
    await expect(card).toContainText('Run the test database.');
    expect(reached).toBe(0);
    await card.locator('button', { hasText: /^Allow once$/ }).click();

    await expect(said.getByText(/^before: /)).toContainText(BLOCKED, { timeout: 60_000 });
    await expect(said.getByText(/^after: /)).toContainText('OK from Docker');
    expect(reached).toBe(1);

    await sendFollowUp(page, `Use Docker ${uniqueMessage('docker').replace(/\W/g, '-')}`);
    await expect(said.getByText(/^docker: /)).toContainText(BLOCKED, { timeout: 60_000 });
    expect(reached).toBe(1);
  });

  test('Always covers a script trigger and an MCP server, until it is revoked', async ({ page }) => {
    const request = apiRequest(page);
    const probe = randomUUID().slice(0, 8);
    const slug = `docker-probe-${probe}`;
    const eventType = `DockerProbe${probe}Requested`;
    const script = `triggers/${slug}/scripts/run.py`;
    const result = `triggers/${slug}/state/said.txt`;
    const server = join(folder, 'mcp-server.py');
    let triggerId: string | undefined;

    const expectTriggerToSay = async (expected: string) => {
      await request.delete(`/api/v1/data/${result}`);
      const emitted = await (await request.post('/api/v1/events/emit', {
        data: { event_type: eventType, payload: { summary: 'Ask Docker.' } },
      })).json();
      expect(emitted.success, JSON.stringify(emitted)).toBe(true);
      await expect.poll(async () => {
        const said = await page.request.get(`/api/v1/data/${result}`);
        return said.ok() ? said.text() : '';
      }, { timeout: 60_000 }).toContain(expected);
    };
    const startServer = () => request.post(`/api/v1/mcp/servers/${slug}/start`, { data: {} });

    try {
      const written = await request.put(`/api/v1/data/${script}`, {
        headers: { 'Content-Type': 'text/plain' }, data: TRIGGER_SCRIPT,
      });
      expect(written.ok()).toBe(true);
      const created = await (await request.post('/api/v1/triggers', {
        data: { name: slug, slug, on: [{ event_type: eventType }], run: { type: 'script', path: script } },
      })).json();
      expect(created.success, JSON.stringify(created)).toBe(true);
      const { triggers } = await (await page.request.get('/api/v1/triggers')).json();
      triggerId = triggers.find((trigger: { name: string }) => trigger.name === slug).id;
      writeFileSync(server, MCP_SERVER);
      psql(`INSERT INTO mcp_servers (id, name, command, args, env) VALUES ('${slug}', '${slug}', 'python3', '["${server}"]'::jsonb, '{}'::jsonb)`);

      await expectTriggerToSay(BLOCKED_WITHOUT_THREAD);
      const refused = await startServer();
      expect(refused.ok()).toBe(false);
      expect(await refused.text()).toContain(BLOCKED_WITHOUT_THREAD);
      expect(reached).toBe(0);

      await navigateToApp(page);
      await waitForEventStream(page);
      await newThread(page);
      await pickComposeDestination(page);
      await sendMessageCapturingThreadId(page, `Ask for Docker ${uniqueMessage('docker').replace(/\W/g, '-')}`);
      const card = page.locator('.permission-body:not(.permission-body-answered):visible');
      await card.locator('button.permission-remember').click({ timeout: 60_000 });
      await page.getByRole('menuitem', { name: /^Always allow/ }).click();
      await expect(page.locator('.response-content:visible').getByText(/^after: /))
        .toContainText('OK from Docker', { timeout: 60_000 });

      await expectTriggerToSay('OK from Docker');
      const started = await startServer();
      expect(started.ok(), await started.text()).toBe(true);
      expect(reached).toBe(3);

      await revokeDocker(page);
      await expectTriggerToSay(BLOCKED_WITHOUT_THREAD);
      expect(reached).toBe(3);
    } finally {
      await request.delete(`/api/v1/mcp/servers/${slug}`);
      if (triggerId) await request.delete(`/api/v1/triggers?id=${triggerId}`);
      for (const path of [script, result]) await request.delete(`/api/v1/data/${path}`);
      await revokeDocker(page);
    }
  });
});
