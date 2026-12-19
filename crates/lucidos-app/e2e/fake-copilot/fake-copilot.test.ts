import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it } from 'vitest';
import { PROTOCOL_VERSION, FIXTURE_VERSION } from './copilot.mjs';

const fakeCopilot = join(__dirname, 'copilot.mjs');
const cleanups: Array<() => Promise<void>> = [];

interface JsonRpcMessage {
  jsonrpc: '2.0';
  id?: string | number;
  method?: string;
  params?: Record<string, unknown>;
  result?: unknown;
  error?: { code: number; message: string; data?: unknown };
}

interface SessionEventRecord {
  id: string;
  timestamp: string;
  parentId: string | null;
  type: string;
  data: Record<string, unknown>;
  ephemeral?: boolean;
}

class FakeCopilotClient {
  private child: ChildProcessWithoutNullStreams;
  private buffer = Buffer.alloc(0);
  private nextId = 1;
  private pending = new Map<
    number,
    { resolve: (msg: JsonRpcMessage) => void; reject: (err: Error) => void }
  >();
  private eventWaiters: Array<{
    predicate: (event: SessionEventRecord) => boolean;
    resolve: (event: SessionEventRecord) => void;
    reject: (err: Error) => void;
    timer: ReturnType<typeof setTimeout>;
  }> = [];
  public events: SessionEventRecord[] = [];
  public serverRequests: Array<{ method: string; params: Record<string, unknown> }> = [];
  public stderr = '';
  public exited: Promise<{ code: number | null; signal: NodeJS.Signals | null }>;
  private requestHandler: (
    method: string,
    params: Record<string, unknown>,
  ) => Promise<unknown> | unknown;

  constructor(options: {
    cwd: string;
    args?: string[];
    env?: Record<string, string>;
    onServerRequest?: (
      method: string,
      params: Record<string, unknown>,
    ) => Promise<unknown> | unknown;
  }) {
    this.requestHandler = options.onServerRequest ?? (() => ({}));
    this.child = spawn(
      process.execPath,
      [fakeCopilot, ...(options.args ?? ['--server', '--stdio', '--no-auto-update', '--no-auto-login'])],
      {
        cwd: options.cwd,
        env: { ...process.env, ...options.env },
        stdio: ['pipe', 'pipe', 'pipe'],
      },
    );

    this.exited = new Promise((resolve) => {
      this.child.on('exit', (code, signal) => {
        for (const entry of this.pending.values()) {
          entry.reject(new Error(`fake-copilot exited (code=${code}, signal=${signal})`));
        }
        this.pending.clear();
        for (const waiter of this.eventWaiters.splice(0)) {
          clearTimeout(waiter.timer);
          waiter.reject(new Error(`fake-copilot exited (code=${code}, signal=${signal})`));
        }
        resolve({ code, signal });
      });
    });

    this.child.stderr.setEncoding('utf8').on('data', (chunk) => {
      this.stderr += chunk;
    });

    this.child.stdout.on('data', (chunk: Buffer) => {
      this.buffer = Buffer.concat([this.buffer, chunk]);
      for (;;) {
        const sep = this.buffer.indexOf('\r\n\r\n');
        if (sep === -1) return;
        const header = this.buffer.subarray(0, sep).toString('ascii');
        const match = /^content-length:\s*(\d+)$/im.exec(header);
        if (!match) throw new Error(`Invalid LSP frame header: ${header}`);
        const length = Number.parseInt(match[1], 10);
        const end = sep + 4 + length;
        if (this.buffer.length < end) return;
        const body = this.buffer.subarray(sep + 4, end).toString('utf8');
        this.buffer = this.buffer.subarray(end);
        this.handleMessage(JSON.parse(body) as JsonRpcMessage);
      }
    });
  }

  private writeFrame(msg: JsonRpcMessage): void {
    const body = JSON.stringify(msg);
    this.child.stdin.write(`Content-Length: ${Buffer.byteLength(body, 'utf8')}\r\n\r\n${body}`);
  }

  private handleMessage(msg: JsonRpcMessage): void {
    if (msg.method === 'session.event' && msg.params) {
      const event = msg.params.event as SessionEventRecord;
      this.events.push(event);
      for (let i = this.eventWaiters.length - 1; i >= 0; i -= 1) {
        const waiter = this.eventWaiters[i];
        if (waiter.predicate(event)) {
          clearTimeout(waiter.timer);
          this.eventWaiters.splice(i, 1);
          waiter.resolve(event);
        }
      }
      return;
    }

    if (msg.method !== undefined && msg.id !== undefined) {
      const params = msg.params ?? {};
      this.serverRequests.push({ method: msg.method, params });
      Promise.resolve(this.requestHandler(msg.method, params))
        .then((result) => {
          this.writeFrame({ jsonrpc: '2.0', id: msg.id, result });
        })
        .catch((err: unknown) => {
          this.writeFrame({
            jsonrpc: '2.0',
            id: msg.id,
            error: { code: -32000, message: err instanceof Error ? err.message : String(err) },
          });
        });
      return;
    }

    if (typeof msg.id === 'number') {
      const entry = this.pending.get(msg.id);
      if (entry) {
        this.pending.delete(msg.id);
        entry.resolve(msg);
      }
    }
  }

  call(method: string, params?: Record<string, unknown>): Promise<JsonRpcMessage> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.writeFrame({ jsonrpc: '2.0', id, method, params });
    });
  }

  waitForEvent(
    predicate: (event: SessionEventRecord) => boolean,
    fromIndex = 0,
    timeoutMs = 5000,
  ): Promise<SessionEventRecord> {
    for (let i = fromIndex; i < this.events.length; i += 1) {
      if (predicate(this.events[i])) return Promise.resolve(this.events[i]);
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.eventWaiters.findIndex((w) => w.resolve === resolve);
        if (idx !== -1) this.eventWaiters.splice(idx, 1);
        reject(new Error(`Timed out waiting for session event after ${timeoutMs}ms`));
      }, timeoutMs);
      this.eventWaiters.push({ predicate, resolve, reject, timer });
    });
  }

  async close(): Promise<void> {
    this.child.stdin.end();
    await this.exited;
  }
}

function makeFixture() {
  const root = mkdtempSync(join(tmpdir(), 'fake-copilot-'));
  const clients: FakeCopilotClient[] = [];
  cleanups.push(async () => {
    await Promise.all(clients.map((c) => c.close().catch(() => {})));
    rmSync(root, { recursive: true, force: true });
  });
  return {
    root,
    start(options: {
      args?: string[];
      env?: Record<string, string>;
      onServerRequest?: (
        method: string,
        params: Record<string, unknown>,
      ) => Promise<unknown> | unknown;
    } = {}) {
      const client = new FakeCopilotClient({
        cwd: root,
        env: { COPILOT_HOME: join(root, 'copilot-home'), ...options.env },
        ...options,
      });
      clients.push(client);
      return client;
    },
  };
}

afterEach(async () => {
  await Promise.all(cleanups.splice(0).map((fn) => fn()));
});

it('prints the pinned version and rejects unknown flags', async () => {
  const f = makeFixture();
  const bad = f.start({ args: ['--unknown-flag'] });
  expect((await bad.exited).code).toBe(1);
  expect(bad.stderr).toContain('Unknown argument');

  const versionOut = await new Promise<string>((resolve, reject) => {
    const child = spawn(process.execPath, [fakeCopilot, '--version'], { stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '';
    child.stdout.setEncoding('utf8').on('data', (c) => { out += c; });
    child.on('error', reject);
    child.on('exit', (code) => {
      if (code === 0) resolve(out.trim());
      else reject(new Error(`exit ${code}`));
    });
  });
  expect(versionOut).toBe(FIXTURE_VERSION);
});

it('speaks protocol-4 LSP framing in both --server and --headless modes', async () => {
  const f = makeFixture();
  for (const args of [
    ['--server', '--stdio', '--no-auto-update', '--no-auto-login'],
    ['--headless', '--no-auto-update', '--stdio'],
  ]) {
    const client = f.start({ args });
    const ping = await client.call('ping', { message: 'hello' });
    expect(ping.error).toBeUndefined();
    expect(ping.result).toMatchObject({
      message: 'hello',
      protocolVersion: PROTOCOL_VERSION,
    });
    await client.close();
  }
});

it('lists models and configurable Fusion tier entitlements and invokes gitHubToken.getToken', async () => {
  const f = makeFixture();
  const client = f.start({
    env: { FAKE_COPILOT_FUSION_TIERS: 'standard,high' },
    onServerRequest: (method) => {
      if (method === 'gitHubToken.getToken') {
        return { kind: 'token', accessToken: 'gho_test_token', expiresIn: 28800, tokenType: 'bearer' };
      }
      return {};
    },
  });

  const listed = await client.call('models.list', { gitHubToken: 'gho_test_token' });
  const result = listed.result as {
    models: Array<{ id: string }>;
    auto: { tiers: Array<{ fusionTier: string; status: { enabled: boolean; reason?: string } }> };
  };
  expect(result.models.map((m) => m.id)).toEqual(
    expect.arrayContaining(['claude-sonnet-4.5', 'gpt-5.4']),
  );
  expect(result.auto.tiers.find((t) => t.fusionTier === 'standard')?.status.enabled).toBe(true);
  expect(result.auto.tiers.find((t) => t.fusionTier === 'high')?.status.enabled).toBe(true);
  expect(result.auto.tiers.find((t) => t.fusionTier === 'max')?.status).toMatchObject({
    enabled: false,
    reason: 'plan_not_entitled',
  });

  const denied = await client.call('session.create', {
    sessionId: 'sess-unentitled',
    model: 'fusion',
    fusionTier: 'max',
    githubTokenProviderRegistrationId: 'reg-1',
  });
  expect(denied.error?.message).toContain("Fusion tier 'max' is not entitled");
  expect(denied.error?.message).toContain('standard, high');

  const created = await client.call('session.create', {
    sessionId: 'sess-high',
    model: 'fusion',
    fusionTier: 'high',
    githubTokenProviderRegistrationId: 'reg-1',
  });
  expect(created.error).toBeUndefined();
  expect(client.serverRequests).toContainEqual(
    expect.objectContaining({
      method: 'gitHubToken.getToken',
      params: expect.objectContaining({ registrationId: 'reg-1', sessionId: 'sess-high' }),
    }),
  );
});

it('streams reasoning, text, fusion_resolved, and registered + unregistered usage', async () => {
  const f = makeFixture();
  const client = f.start();
  await client.call('session.create', { sessionId: 'sess-fusion', model: 'fusion', fusionTier: 'high' });

  const from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-fusion', prompt: '[copilot:fusion-unregistered]' });
  await client.waitForEvent((e) => e.type === 'session.idle', from);

  const turnEvents = client.events.slice(from);
  expect(turnEvents.some((e) => e.type === 'session.fusion_resolved')).toBe(true);
  expect(turnEvents.some((e) => e.type === 'assistant.reasoning_delta')).toBe(true);
  expect(turnEvents.some((e) => e.type === 'assistant.message_delta')).toBe(true);

  const usages = turnEvents.filter((e) => e.type === 'assistant.usage').map((e) => e.data);
  expect(usages).toHaveLength(2);
  expect(usages[0]).toMatchObject({
    model: 'claude-opus-5-5',
    inputTokens: 120,
    outputTokens: 24,
    cacheReadTokens: 20,
  });
  expect(usages[1]).toMatchObject({
    model: 'MAI-Code-2',
    inputTokens: 500,
    outputTokens: 100,
    cacheReadTokens: 100,
    cacheWriteTokens: 50,
    cost: 2.5,
    copilotUsage: { totalNanoAiu: 1500000 },
  });
});

it('gates tool execution through preToolUse hook and permission.requested', async () => {
  const f = makeFixture();
  let hookDecision: 'allow' | 'deny' = 'allow';
  const client = f.start({
    onServerRequest: (method) => {
      if (method === 'hooks.invoke') {
        return {
          output:
            hookDecision === 'allow'
              ? { permissionDecision: 'allow' }
              : { permissionDecision: 'deny', permissionDecisionReason: 'Blocked by test hook' },
        };
      }
      return {};
    },
  });

  await client.call('session.create', { sessionId: 'sess-tool', model: 'claude-sonnet-4.5' });

  hookDecision = 'deny';
  let from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-tool', prompt: '[copilot:bash]' });
  await client.waitForEvent((e) => e.type === 'session.idle', from);
  expect(existsSync(join(f.root, 'copilot-marker.txt'))).toBe(false);
  expect(
    client.events.slice(from).find((e) => e.type === 'tool.execution_complete')?.data,
  ).toMatchObject({ success: false });

  hookDecision = 'allow';
  from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-tool', prompt: '[copilot:bash]' });
  const permEvent = await client.waitForEvent((e) => e.type === 'permission.requested', from);
  await client.call('session.permissions.handlePendingPermissionRequest', {
    sessionId: 'sess-tool',
    requestId: permEvent.data.requestId,
    result: { kind: 'approved' },
  });
  await client.waitForEvent((e) => e.type === 'session.idle', from);
  expect(readFileSync(join(f.root, 'copilot-marker.txt'), 'utf8')).toBe('ran\n');
  expect(
    client.events.slice(from).find((e) => e.type === 'tool.execution_complete')?.data,
  ).toMatchObject({ success: true });
});

it('routes userInput.request for question cards and supports mid-turn abort', async () => {
  const f = makeFixture();
  const client = f.start({
    onServerRequest: (method) => {
      if (method === 'userInput.request') {
        return { answer: 'High', wasFreeform: false };
      }
      return {};
    },
  });

  await client.call('session.create', { sessionId: 'sess-q', model: 'fusion' });
  let from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-q', prompt: '[copilot:question]' });
  await client.waitForEvent((e) => e.type === 'session.idle', from);
  expect(
    client.events.slice(from).find((e) => e.type === 'assistant.message')?.data.content,
  ).toBe('User answered: High');

  from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-q', prompt: '[copilot:slow]' });
  await client.waitForEvent((e) => e.type === 'assistant.reasoning_delta', from);
  await client.call('session.abort', { sessionId: 'sess-q' });
  const idle = await client.waitForEvent((e) => e.type === 'session.idle', from);
  expect(idle.data.aborted).toBe(true);
});

it('forks a read-only session with empty availableTools, resumes across restarts, and crashes on [copilot:crash]', async () => {
  const f = makeFixture();
  const first = f.start();
  await first.call('session.create', { sessionId: 'sess-persist', model: 'fusion' });
  await first.call('session.send', { sessionId: 'sess-persist', prompt: '[copilot:text]' });
  await first.waitForEvent((e) => e.type === 'session.idle');

  const forked = await first.call('sessions.fork', { sessionId: 'sess-persist' });
  const forkedId = (forked.result as { sessionId: string }).sessionId;
  await first.call('session.resume', { sessionId: forkedId, availableTools: [] });
  const from = first.events.length;
  await first.call('session.send', { sessionId: forkedId, prompt: '[copilot:bash]' });
  await first.waitForEvent((e) => e.type === 'session.idle', from);
  expect(
    first.events.slice(from).find((e) => e.type === 'tool.execution_complete')?.data,
  ).toMatchObject({ success: false });
  expect(existsSync(join(f.root, 'copilot-marker.txt'))).toBe(false);
  await first.close();

  const second = f.start();
  await second.call('session.resume', { sessionId: 'sess-persist' });
  const history = await second.call('session.getMessages', { sessionId: 'sess-persist' });
  expect(((history.result as { events: unknown[] }).events).length).toBeGreaterThan(0);

  void second.call('session.send', { sessionId: 'sess-persist', prompt: '[copilot:crash]' }).catch(() => {});
  const exit = await second.exited;
  expect(exit.code).toBe(1);
  expect(second.stderr).toContain('Copilot runtime fatal crash');
});

it('supports immediate steering, model/tier switching, and interactive permission denial', async () => {
  const f = makeFixture();
  const client = f.start({
    env: { FAKE_COPILOT_FUSION_TIERS: 'standard,high' },
    onServerRequest: (method) => {
      if (method === 'hooks.invoke') return { output: { permissionDecision: 'allow' } };
      return {};
    },
  });

  await client.call('session.create', { sessionId: 'sess-steer', model: 'fusion', fusionTier: 'standard' });

  const switched = await client.call('session.model.switchTo', {
    sessionId: 'sess-steer',
    modelId: 'fusion',
    fusionTier: 'high',
  });
  expect(switched.error).toBeUndefined();
  expect(switched.result).toMatchObject({ modelId: 'fusion', fusionTier: 'high' });

  const badSwitch = await client.call('session.setModel', {
    sessionId: 'sess-steer',
    model: 'fusion',
    fusionTier: 'max',
  });
  expect(badSwitch.error?.message).toContain("Fusion tier 'max' is not entitled");

  let from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-steer', prompt: '[copilot:bash]' });
  const perm = await client.waitForEvent((e) => e.type === 'permission.requested', from);
  await client.call('session.permissions.handlePendingPermissionRequest', {
    sessionId: 'sess-steer',
    requestId: perm.data.requestId,
    result: { kind: 'denied-interactively-by-user' },
  });
  await client.waitForEvent((e) => e.type === 'session.idle', from);
  expect(existsSync(join(f.root, 'copilot-marker.txt'))).toBe(false);
  expect(
    client.events.slice(from).find((e) => e.type === 'tool.execution_complete')?.data,
  ).toMatchObject({ success: false });

  from = client.events.length;
  await client.call('session.send', { sessionId: 'sess-steer', prompt: '[copilot:slow]' });
  await client.waitForEvent((e) => e.type === 'assistant.reasoning_delta', from);
  await client.call('session.send', {
    sessionId: 'sess-steer',
    prompt: 'change direction',
    mode: 'immediate',
  });
  await client.waitForEvent((e) => e.type === 'session.idle', from);
  expect(
    client.events.slice(from).find((e) => e.type === 'assistant.message')?.data.content,
  ).toContain('Steered: change direction');
});
