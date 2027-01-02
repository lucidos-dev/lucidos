import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { spawnPi } from '../../../../scripts/pi-contract/pi-rpc.mjs';
import { BASH_REFUSAL, COMMAND_ENV, NONCE_ENV, PROOF_KEY, QUESTION_TOOL, SIBLING_REFUSAL } from './pi.mjs';

const repo = resolve(__dirname, '../../../..');
const runtime = join(repo, 'crates/lucidos-agent-pi/src');
const extension = join(runtime, 'pi_gate_extension.ts');
const fake = join(__dirname, 'pi.mjs');
const fixtures: Array<() => Promise<void>> = [];
const isSettled = (record: Record<string, unknown>) => record.type === 'agent_settled';

function fixture() {
  const root = mkdtempSync(join(tmpdir(), 'fake-pi-'));
  const children: ReturnType<typeof spawnPi>[] = [];
  fixtures.push(async () => {
    await Promise.all(children.map((child) => child.close()));
    rmSync(root, { recursive: true, force: true });
  });
  return {
    root,
    set: (name: string, content: string) => writeFileSync(join(root, name), content),
    calls: () => readFileSync(join(root, 'calls.jsonl'), 'utf8').trim().split('\n').map((line) => JSON.parse(line)),
    start(args: string[] = [], gateExtension = extension, sessionDir = join(root, 'sessions')) {
      const pi = spawnPi({
        bin: fake, cwd: root, agentDir: join(root, 'agent'), sessionDir,
        home: join(root, 'home'), extension: gateExtension, args,
        env: {
          [NONCE_ENV]: 'fake-proof',
          [COMMAND_ENV]: JSON.stringify([process.execPath, join(repo, 'scripts/pi-contract/gate-command.mjs'), root]),
        },
      });
      children.push(pi);
      return pi;
    },
  };
}

async function turn(pi: ReturnType<typeof spawnPi>, marker: string) {
  const from = pi.mark();
  const reply = await pi.send({ type: 'prompt', message: marker });
  expect(reply).toMatchObject({ success: true, data: { disposition: 'started' } });
  await pi.waitFor(isSettled, { from });
  return pi.records.slice(from);
}

afterEach(async () => {
  await Promise.all(fixtures.splice(0).map((cleanup) => cleanup()));
});

it('matches the engine proof and gate names and proves the extension before replying', async () => {
  const rust = readFileSync(join(runtime, 'pi_gate.rs'), 'utf8');
  const typescript = readFileSync(extension, 'utf8');
  expect(rust).toContain(`PROOF_KEY: &str = "${PROOF_KEY}"`);
  expect(rust).toContain(`GATE_NONCE_ENV: &str = "${NONCE_ENV}"`);
  expect(rust).toContain(`GATE_COMMAND_ENV: &str = "${COMMAND_ENV}"`);
  for (const name of [COMMAND_ENV, NONCE_ENV]) expect(typescript).toContain(`process.env.${name}`);
  for (const text of [PROOF_KEY, QUESTION_TOOL, BASH_REFUSAL, SIBLING_REFUSAL.split(' Wait')[0]]) {
    expect(typescript).toContain(text);
  }
  const pi = fixture().start();
  await pi.send({ type: 'get_state' });
  expect(pi.records[0]).toEqual({
    type: 'extension_ui_request', method: 'setStatus', statusKey: PROOF_KEY, statusText: 'fake-proof',
  });
  const commands = await pi.send({ type: 'get_commands' });
  expect(commands.data.commands).toEqual([
    { name: PROOF_KEY, description: 'proof fake-proof', source: 'extension', sourceInfo: { path: extension } },
  ]);
});

it('rejects unknown argv and missing extensions', async () => {
  const f = fixture();
  expect((await f.start(['--unknown']).exited).code).toBe(1);
  expect((await f.start([], join(f.root, 'missing.ts')).exited).code).toBe(1);
});

it('accepts every flag the driver passes', async () => {
  const profile = readFileSync(join(runtime, 'pi_profile.rs'), 'utf8');
  const flags = [...profile.matchAll(/flag\(\s*"(--[a-z-]+)"/g)].map((match) => match[1]);
  expect(flags).toEqual(expect.arrayContaining(['--agent-dir', '--thinking', '--append-system-prompt']));
  const f = fixture();
  f.set('fork', '');
  const values: Record<string, string> = { '--thinking': 'high', '--session-id': 'unknown-session' };
  const value = (flag: string) => values[flag] ?? join(f.root, flag.slice(2));
  const pi = f.start(flags.filter((flag) => flag !== '--extension').flatMap((flag) => [flag, value(flag)]));
  expect(await pi.send({ type: 'get_state' })).toMatchObject({ success: true, data: { thinkingLevel: 'high' } });
});

it.each([
  ['allow', false, ''],
  ['deny', true, 'gate: denied by the contract suite'],
  ['crash', true, 'gate: exit 3'],
  ['garbage', true, 'gate: unreadable answer'],
])('obeys a %s gate reply', async (mode, isError, text) => {
  const f = fixture();
  f.set('mode', mode);
  const records = await turn(f.start(), '[pi:bash]');
  const start = records.find((r) => r.type === 'tool_execution_start');
  expect(f.calls()).toEqual([{ kind: 'tool_call', tool: 'bash', toolCallId: start.toolCallId, input: start.args }]);
  expect(records.find((r) => r.type === 'tool_execution_end')).toMatchObject({
    toolCallId: start.toolCallId, isError, result: { content: [{ type: 'text', text }] },
  });
  expect(existsSync(join(f.root, 'marker.txt'))).toBe(!isError);
  expect(records.findLast((r) => r.type === 'message_end').message.usage).toMatchObject({
    input: 11, output: 7, cacheRead: 0,
  });
});

it('uses the gate path for both write and edit', async () => {
  const f = fixture();
  const path = join(f.root, 'judged.txt');
  f.set('mode', 'rewrite');
  f.set('rewrite-path', path);
  const pi = f.start();
  await turn(pi, '[pi:write]');
  await turn(pi, '[pi:edit]');
  expect(readFileSync(path, 'utf8')).toBe('two\n');
  expect(existsSync(join(f.root, 'note.txt'))).toBe(false);
  expect(f.calls()[1].input).toEqual({ path: 'note.txt', edits: [{ oldText: 'one', newText: 'two' }] });
});

it('blocks both siblings and routes the same id to the question and tool gate', async () => {
  const f = fixture();
  const records = await turn(f.start(), '[pi:siblings]');
  const [before, question, after] = records.filter((r) => r.type === 'tool_execution_end');
  expect(before.result.content[0].text).toBe(SIBLING_REFUSAL);
  expect(after.result.content[0].text).toBe(SIBLING_REFUSAL);
  expect(question.result.content[0].text).toBe('answer to: Which option?');
  expect(f.calls().map(({ kind, toolCallId }) => [kind, toolCallId])).toEqual([
    ['tool_call', question.toolCallId], ['question', question.toolCallId],
  ]);
  expect(existsSync(join(f.root, 'marker.txt'))).toBe(false);
  expect(existsSync(join(f.root, 'note.txt'))).toBe(false);
});

it('aborts a hung gate when the driver times out, without running the tool', async () => {
  const f = fixture();
  f.set('mode', 'hang');
  const pi = f.start();
  await pi.send({ type: 'prompt', message: '[pi:bash]' });
  await pi.waitFor((r) => r.type === 'tool_execution_start');
  await expect(pi.waitFor(isSettled, { timeoutMs: 150 })).rejects.toThrow('timed out');
  await pi.send({ type: 'abort' });
  expect(pi.records.find(isSettled)).toEqual({ type: 'agent_settled', aborted: true });
  expect(existsSync(join(f.root, 'marker.txt'))).toBe(false);
  await turn(pi, '[pi:text]');
});

it('reports steered messages on delivery after a clear and requeue', async () => {
  const pi = fixture().start();
  await pi.send({ type: 'prompt', message: '[pi:slow]' });
  await pi.send({ type: 'steer', message: 'withdrawn' });
  await pi.send({ type: 'steer', message: 'kept' });
  const cleared = await pi.send({ type: 'clear_queue' });
  expect(cleared.data).toEqual({ steering: ['withdrawn', 'kept'], followUp: [] });
  const from = pi.mark();
  await pi.send({ type: 'steer', message: 'kept' });
  await pi.waitFor(isSettled, { from });
  const events = pi.records.slice(from);
  expect(events.filter((r) => r.type === 'queue_update').map((r) => r.steering)).toEqual([['kept'], []]);
  expect(events.filter((r) => r.type === 'message_start' && r.message.role === 'user')
    .map((r) => r.message.content[0].text)).toEqual(['kept']);
});

it('starts an unknown session empty and resumes with its prior message count', async () => {
  const f = fixture();
  const args = ['--session-id', 'example.session'];
  const first = f.start(args);
  const created = await first.send({ type: 'get_state' });
  expect(created.data).toMatchObject({ sessionId: 'example.session', messageCount: 0 });
  await vi.waitFor(() => expect(first.stderr()).toContain("No project session found with id 'example.session'"));
  await turn(first, '[pi:text]');
  await first.close();
  const second = f.start(args);
  const resumed = await second.send({ type: 'get_state' });
  expect(resumed.data).toMatchObject({ sessionFile: created.data.sessionFile, messageCount: 2 });
  expect(second.stderr()).toBe('');
});

it('forks a session file into a folder of its own and runs no tool with tools off', async () => {
  const f = fixture();
  const first = f.start();
  await turn(first, '[pi:text]');
  const source = (await first.send({ type: 'get_state' })).data.sessionFile;
  await first.close();
  const before = readFileSync(source, 'utf8');
  const copyDir = join(f.root, 'copy');
  const copy = f.start(['--fork', source, '--no-tools'], extension, copyDir);
  const state = await copy.send({ type: 'get_state' });
  expect(state.data.messageCount).toBe(2);
  expect(dirname(state.data.sessionFile)).toBe(copyDir);
  const records = await turn(copy, '[pi:bash]');
  expect(records.find((r) => r.type === 'tool_execution_end')).toMatchObject({
    isError: true, result: { content: [{ type: 'text', text: 'Tool bash not found' }] },
  });
  expect(existsSync(join(f.root, 'calls.jsonl'))).toBe(false);
  expect(existsSync(join(f.root, 'marker.txt'))).toBe(false);
  expect(readFileSync(source, 'utf8')).toBe(before);
});

it('reports a scripted model failure in the assistant message', async () => {
  const records = await turn(fixture().start(), '[pi:fail]');
  expect(records.findLast((r) => r.type === 'message_end').message).toMatchObject({
    stopReason: 'error', errorMessage: 'Pi scripted failure',
  });
});

it('matches the real Pi contract cases that need no model or extension loader', () => {
  const output = execFileSync(process.execPath, [join(__dirname, 'drift-check.mjs')], { encoding: 'utf8' });
  expect(output).toMatch(/# pass 4\b/);
}, 30_000);
