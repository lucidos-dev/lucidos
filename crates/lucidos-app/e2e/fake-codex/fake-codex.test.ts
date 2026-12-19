import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from 'vitest';
import { diffShapes, shapeOf, signature, unknownKinds } from './drift-check.mjs';

const fake = fileURLToPath(new URL('./codex.mjs', import.meta.url));
const checker = fileURLToPath(new URL('./drift-check.mjs', import.meta.url));
const CHECKER_RUN_MS = 60_000;
const CHECKER_RUNS = 5;

test('fake app-server correlates replies, streams both phases, and terminates', () => {
  const commands = [
    { id: 1, method: 'initialize', params: {} },
    { method: 'initialized' },
    { id: 2, method: 'thread/start', params: {} },
    { id: 3, method: 'turn/start', params: {
      threadId: '00000000-0000-4000-8000-000000000001',
      input: [{ type: 'text', text: 'Say Ready in commentary, then reply OK.' }],
    } },
    { id: 4, method: 'turn/start', params: { threadId: 'missing', input: [] } },
    { id: 5, method: 'turn/start', params: {
      threadId: '00000000-0000-4000-8000-000000000001',
      input: [{ type: 'text', text: 'Simulate a failed turn.' }],
    } },
  ];
  const run = spawnSync(process.execPath, [fake, 'app-server'], {
    input: commands.map((line) => JSON.stringify(line)).join('\n') + '\n',
    encoding: 'utf8',
    env: {},
    timeout: CHECKER_RUN_MS,
  });
  expect(run.stderr).toBe('');
  expect(run.status).toBe(0);
  const frames = run.stdout.trim().split('\n').map((line) => JSON.parse(line));
  expect(frames.filter((frame) => frame.id !== undefined).map((frame) => frame.id)).toEqual([1, 2, 3, 4, 5]);
  const messages = frames.filter((frame) => frame.method === 'item/completed' && frame.params.item.type === 'agentMessage');
  expect(messages.map((frame) => frame.params.item.phase)).toEqual(['commentary', 'final_answer']);
  for (const { params: { item } } of messages) {
    expect(frames.filter((frame) => frame.method === 'item/agentMessage/delta' && frame.params.itemId === item.id)
      .map((frame) => frame.params.delta).join('')).toBe(item.text);
  }
  expect(frames.find((frame) => frame.method === 'turn/completed')?.params.turn).toMatchObject({
    id: frames.find((frame) => frame.id === 3).result.turn.id,
    status: 'completed',
  });
  expect(frames.find((frame) => frame.id === 4).error.message).toMatch(/thread/i);
  const error = frames.find((frame) => frame.method === 'error').params.error;
  expect(frames.at(-1)).toMatchObject({
    method: 'turn/completed',
    params: { turn: { status: 'failed', error: { message: error.message } } },
  });
});

test('signatures preserve message phase and field types but abstract IDs and text', () => {
  const frame = (id: string, text: string, phase: string) => ({
    method: 'item/completed', params: { threadId: id, turnId: id, item: { type: 'agentMessage', id, text, phase } },
  });
  const real = shapeOf([frame('real', 'hello', 'final_answer')]);
  expect(shapeOf([frame('fake', 'different text', 'final_answer')])).toEqual(real);
  expect(diffShapes(real, shapeOf([frame('fake', 'hello', 'commentary')]))).toEqual([expect.stringMatching(/^#0: real .*final_answer.* \| fake .*commentary/)]);
  expect(signature(frame('real', 'hello', 'final_answer'))).not.toEqual(
    signature({ ...frame('real', 'hello', 'final_answer'), params: { item: { type: 'agentMessage' } } }),
  );
});

test('response correlation does not depend on notification arrival order', () => {
  const reply = { id: 5, result: { turn: { id: 'turn' } } };
  const started = { method: 'turn/started', params: { threadId: 'thread', turn: { id: 'turn' } } };
  expect(shapeOf([reply, started])).toEqual(shapeOf([started, reply]));
});

test('ignored line kinds yield deduplicated notices', () => {
  const future = { method: 'future/event', params: {} };
  expect(unknownKinds([{ method: 'thread/status/changed' }, future, future])).toEqual(['future/event']);
});

test('consecutive chunks collapse without hiding a change in field type', () => {
  const delta = (text: unknown) => ({
    method: 'item/agentMessage/delta',
    params: { threadId: 'thread', turnId: 'turn', itemId: 'item', delta: text },
  });
  expect(shapeOf([delta('O'), delta('K')])).toEqual(shapeOf([delta('OK')]));
  expect(shapeOf([delta('O'), delta(42)])).toHaveLength(2);
});

test('drift CLI reports success, ignored notices, drift and an unavailable real binary', () => {
  const dir = mkdtempSync(join(tmpdir(), 'fake-codex-test-'));
  const real = join(dir, 'codex.mjs');
  const run = () => spawnSync(process.execPath, [checker, '--real', real], {
    encoding: 'utf8',
    timeout: CHECKER_RUN_MS,
  });
  try {
    expect(run()).toMatchObject({ status: 2, stdout: expect.stringMatching(/^UNKNOWN: /) });
    const source = readFileSync(fake, 'utf8').replace(
      "reply({ userAgent: 'fake-codex' });",
      "notify('future/event', {}); reply({ userAgent: 'fake-codex' });",
    );
    writeFileSync(real, source, { mode: 0o755 });
    const inStep = run();
    expect(inStep.status).toBe(0);
    expect(inStep.stdout).toContain('NOTICE probe: real sends future/event, which the engine ignores');
    expect(inStep.stdout).toMatch(/IN STEP\n$/);

    writeFileSync(real, source.replace("message('commentary', 'Ready')", '{}'));
    expect(run()).toMatchObject({ status: 0, stdout: expect.stringMatching(/IN STEP\n$/) });

    writeFileSync(real, source.replace("message('final_answer'", "message('commentary'"));
    const drift = run();
    expect(drift.status).toBe(1);
    expect(drift.stdout).toMatch(/DRIFT first #\d+: real .*commentary.* \| fake .*final_answer/);
    expect(drift.stdout).toMatch(/DRIFT: the fake no longer matches the real Codex\n$/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}, CHECKER_RUNS * CHECKER_RUN_MS);
