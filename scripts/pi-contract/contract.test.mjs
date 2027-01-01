import assert from 'node:assert/strict';
import http from 'node:http';
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { held, startModelServer, text, toolCall, toolCalls } from './model-server.mjs';
import { spawnPi } from './pi-rpc.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const BIN = process.env.PI_CONTRACT_BIN;
const EXTENSION = join(HERE, '../../crates/lucidos-agent-pi/src/pi_gate_extension.ts');
const NONCE = 'contract-nonce';
const PROOF_KEY = 'lucidos-gate';
const CONTRACT_MODEL = 'contract/contract-model';
const VERTEX_LEVELS = {
  'gemini-4-argon': ['low', 'medium', 'high'],
  'gemini-4-carbon': ['low', 'medium', 'high'],
  'gemini-4-hydrogen': ['low', 'medium', 'high', 'xhigh'],
  'gemini-4-neon': ['low', 'medium', 'high', 'xhigh'],
};

function vertexProvider(baseUrl, apiKey = 'contract-key') {
  return {
    baseUrl,
    api: 'google-vertex',
    apiKey,
    models: [
      {
        id: 'gemini-4-argon',
        name: 'Gemini 4 Argon',
        reasoning: true,
        input: ['text', 'image'],
        contextWindow: 1048576,
        maxTokens: 32768,
        thinkingLevelMap: { off: null, minimal: null },
      },
      {
        id: 'gemini-4-carbon',
        name: 'Gemini 4 Carbon',
        reasoning: true,
        input: ['text', 'image'],
        contextWindow: 1048576,
        maxTokens: 32768,
        thinkingLevelMap: { off: null, minimal: null },
      },
      {
        id: 'gemini-4-hydrogen',
        name: 'Gemini 4 Hydrogen',
        reasoning: true,
        input: ['text', 'image'],
        contextWindow: 1048576,
        maxTokens: 65536,
        thinkingLevelMap: { off: null, minimal: null, xhigh: 'xhigh' },
      },
      {
        id: 'gemini-4-neon',
        name: 'Gemini 4 Neon',
        reasoning: true,
        input: ['text', 'image'],
        contextWindow: 1048576,
        maxTokens: 65536,
        thinkingLevelMap: { off: null, minimal: null, xhigh: 'xhigh' },
      },
    ],
  };
}

const FOREIGN_HOST = 'pi-contract.invalid';
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
const FULL_WINDOW = { promptTokenCount: 199000, candidatesTokenCount: 7, totalTokenCount: 199007 };
const AS_ROOT = process.getuid?.() === 0;
const ROOT_SKIP = AS_ROOT && 'root writes to a read-only folder, so this case proves nothing when run as root';

assert.ok(BIN, 'PI_CONTRACT_BIN must name the pi executable under test');

const isProof = (r) =>
  r.type === 'extension_ui_request' && r.method === 'setStatus' && r.statusKey === PROOF_KEY && r.statusText === NONCE;
const isSettled = (r) => r.type === 'agent_settled';

function tree(dir) {
  const out = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) out.push(`${path}/`, ...tree(path));
    else out.push(`${path}:${readFileSync(path, 'utf8')}`);
  }
  return out.sort();
}

function contractProvider(baseUrl) {
  return {
    baseUrl,
    api: 'google-generative-ai',
    apiKey: 'contract-key',
    models: [{ id: 'contract-model', reasoning: true, input: ['text'], contextWindow: 200000, maxTokens: 8192 }],
  };
}

function proxyTrap(server) {
  return { HTTPS_PROXY: server.proxyUrl, HTTP_PROXY: server.proxyUrl, NO_PROXY: '127.0.0.1' };
}

async function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'pi-contract-'));
  const dirs = {};
  for (const name of ['cwd', 'agent', 'sessions', 'home', 'control']) {
    dirs[name] = join(root, name);
    mkdirSync(dirs[name]);
  }
  const server = await startModelServer();
  const children = [];
  let outboundExpected = false;

  writeFileSync(
    join(dirs.agent, 'models.json'),
    JSON.stringify({
      providers: {
        contract: contractProvider(server.baseUrl),
        'google-vertex': vertexProvider(`http://127.0.0.1:${server.port}`),
      },
    }),
  );

  t.after(async () => {
    for (const child of children) await child.close();
    await server.close();
    chmodSync(dirs.agent, 0o755);
    rmSync(root, { recursive: true, force: true });
    if (!outboundExpected) assert.deepEqual(server.state.connects, [], 'pi tried to reach the network');
  });

  return {
    root,
    dirs,
    server,
    setMode: (mode) => writeFileSync(join(dirs.control, 'mode'), mode),
    set: (name, value) => writeFileSync(join(dirs.control, name), value),
    release: () => writeFileSync(join(dirs.control, 'release'), ''),
    expectOutbound: () => {
      outboundExpected = true;
    },
    gateCalls: () =>
      existsSync(join(dirs.control, 'calls.jsonl'))
        ? readFileSync(join(dirs.control, 'calls.jsonl'), 'utf8').trim().split('\n').map((l) => JSON.parse(l))
        : [],
    spawn({ extension = EXTENSION, model = CONTRACT_MODEL, args = [], env = {} } = {}) {
      const pi = spawnPi({
        bin: BIN,
        cwd: dirs.cwd,
        agentDir: dirs.agent,
        sessionDir: dirs.sessions,
        home: dirs.home,
        extension,
        model,
        args,
        env: {
          LUCIDOS_PI_GATE_NONCE: NONCE,
          LUCIDOS_PI_GATE_COMMAND: JSON.stringify([process.execPath, join(HERE, 'gate-command.mjs'), dirs.control]),
          ...proxyTrap(server),
          ...env,
        },
      });
      children.push(pi);
      return pi;
    },
  };
}

async function turn(pi, message) {
  const from = pi.mark();
  const response = await pi.send({ type: 'prompt', message });
  assert.equal(response.success, true, JSON.stringify(response));
  assert.equal(response.data.disposition, 'started');
  await pi.waitFor(isSettled, { from, label: 'agent_settled' });
  return pi.records.slice(from);
}

async function until(check, label) {
  const deadline = Date.now() + 15000;
  while (!check()) {
    assert.ok(Date.now() < deadline, `timed out waiting for ${label}`);
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
}

function sentToModel(request) {
  return JSON.stringify(request.body.contents);
}

test('the gate proves itself before the first command is answered', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  const state = await pi.send({ type: 'get_state' });
  assert.equal(state.success, true);
  const proofAt = pi.records.findIndex(isProof);
  const stateAt = pi.records.indexOf(state);
  assert.ok(proofAt >= 0 && proofAt < stateAt, 'the proof precedes the first response');

  const commands = await pi.send({ type: 'get_commands' });
  const gate = commands.data.commands.filter((c) => c.name === PROOF_KEY);
  assert.equal(gate.length, 1);
  assert.equal(gate[0].source, 'extension');
  assert.equal(gate[0].sourceInfo.path, EXTENSION);
  assert.deepEqual(commands.data.commands.map((c) => c.name), [PROOF_KEY]);
});

test('no extension means no proof', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn({ extension: null });
  await pi.send({ type: 'get_state' });
  const commands = await pi.send({ type: 'get_commands' });
  assert.equal(pi.records.some(isProof), false);
  assert.deepEqual(commands.data.commands, []);
});

test('an extension that cannot load stops pi', async (t) => {
  const f = await fixture(t);
  for (const [name, source] of [
    ['throws.ts', 'export default function () { throw new Error("boom"); }\n'],
    ['syntax.ts', 'export default function ( {\n'],
  ]) {
    const path = join(f.root, name);
    writeFileSync(path, source);
    const pi = f.spawn({ extension: path });
    const exit = await pi.exited;
    assert.notEqual(exit.code, 0, `${name}: ${pi.stderr()}`);
    assert.equal(pi.records.some(isProof), false);
  }
  const missing = f.spawn({ extension: join(f.root, 'absent.ts') });
  assert.notEqual((await missing.exited).code, 0);
});

test('an allowed tool call runs and reports usage', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'echo ran > marker.txt' }), text('finished'));
  const records = await turn(pi, 'write the marker');

  assert.equal(readFileSync(join(f.dirs.cwd, 'marker.txt'), 'utf8'), 'ran\n');
  assert.deepEqual(
    f.gateCalls(),
    [{ kind: 'tool_call', tool: 'bash', toolCallId: records.find((r) => r.type === 'tool_execution_start').toolCallId, input: { command: 'echo ran > marker.txt' } }],
  );
  const start = records.find((r) => r.type === 'tool_execution_start');
  assert.equal(start.toolName, 'bash');
  assert.deepEqual(start.args, { command: 'echo ran > marker.txt' });
  const end = records.find((r) => r.type === 'tool_execution_end');
  assert.equal(end.isError, false);

  const last = records.filter((r) => r.type === 'message_end' && r.message.role === 'assistant').at(-1).message;
  assert.equal(last.stopReason, 'stop');
  assert.deepEqual(
    { input: last.usage.input, output: last.usage.output, cacheRead: last.usage.cacheRead },
    { input: 11, output: 7, cacheRead: 0 },
  );
  assert.deepEqual(records.at(-1), { type: 'agent_settled', aborted: false });

  const tools = f.server.state.requests[0].body.tools[0].functionDeclarations.map((d) => d.name);
  assert.deepEqual(tools, ['read', 'bash', 'edit', 'write', 'ask_user_question']);
});

for (const [name, mode, env] of [
  ['a denial', 'deny', {}],
  ['a crashing gate', 'crash', {}],
  ['an unreadable verdict', 'garbage', {}],
  ['a missing gate command', 'allow', { LUCIDOS_PI_GATE_COMMAND: '[]' }],
  ['an unreadable gate command', 'allow', { LUCIDOS_PI_GATE_COMMAND: 'not json' }],
  ['a gate command that is no argv', 'allow', { LUCIDOS_PI_GATE_COMMAND: '[7]' }],
  ['a gate command that cannot start', 'allow', { LUCIDOS_PI_GATE_COMMAND: '["/nonexistent/lucidos"]' }],
]) {
  test(`${name} blocks the tool call`, async (t) => {
    const f = await fixture(t);
    f.setMode(mode);
    const pi = f.spawn({ env });
    f.server.script(toolCall('bash', { command: 'echo ran > marker.txt' }), text('gave up'));
    const records = await turn(pi, 'write the marker');

    assert.equal(existsSync(join(f.dirs.cwd, 'marker.txt')), false);
    const end = records.find((r) => r.type === 'tool_execution_end');
    assert.equal(end.isError, true);
    assert.match(JSON.stringify(end.result), /gate: /);
    assert.match(sentToModel(f.server.state.requests[1]), /gate: /);
  });
}

test('a tool_call handler that throws blocks the tool call', async (t) => {
  const f = await fixture(t);
  const path = join(f.root, 'throwing-gate.ts');
  writeFileSync(path, 'export default function (pi) { pi.on("tool_call", () => { throw new Error("gate: thrown"); }); }\n');
  const pi = f.spawn({ extension: path });
  f.server.script(toolCall('bash', { command: 'echo ran > marker.txt' }), text('gave up'));
  const records = await turn(pi, 'write the marker');

  assert.equal(existsSync(join(f.dirs.cwd, 'marker.txt')), false);
  assert.equal(records.find((r) => r.type === 'tool_execution_end').isError, true);
  assert.match(sentToModel(f.server.state.requests[1]), /gate: thrown/);
});

test('the gate sees each file tool in the shape Lucidos maps', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(
    toolCall('write', { path: 'note.txt', content: 'one\n' }),
    toolCall('edit', { path: 'note.txt', oldText: 'one', newText: 'two' }),
    toolCall('read', { path: 'note.txt', limit: 5 }),
    text('done'),
  );
  const records = await turn(pi, 'write, edit and read');

  assert.equal(readFileSync(join(f.dirs.cwd, 'note.txt'), 'utf8'), 'two\n');
  const mapped = [
    ['write', { path: 'note.txt', content: 'one\n' }],
    ['edit', { path: 'note.txt', edits: [{ oldText: 'one', newText: 'two' }] }],
    ['read', { path: 'note.txt', limit: 5 }],
  ];
  assert.deepEqual(f.gateCalls().map((c) => [c.tool, c.input]), mapped);
  assert.deepEqual(
    records.filter((r) => r.type === 'tool_execution_start').map((r) => [r.toolName, r.args]),
    [mapped[0], ['edit', { path: 'note.txt', oldText: 'one', newText: 'two' }], mapped[2]],
    'the start record carries an edit as the model wrote it, before pi folds it into `edits`',
  );
});

test('the path the gate returns is the path pi opens', async (t) => {
  const f = await fixture(t);
  const judged = join(f.dirs.cwd, 'judged.txt');
  f.setMode('rewrite');
  f.set('rewrite-path', judged);
  const pi = f.spawn();
  f.server.script(toolCall('write', { path: '~/asked.txt', content: 'x' }), text('done'));
  await turn(pi, 'write the file');

  assert.equal(readFileSync(judged, 'utf8'), 'x');
  assert.equal(existsSync(join(f.dirs.home, 'asked.txt')), false);
});

test('a question goes through the gate and its answer reaches the model', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  const emits = { event_type: 'ColourSelected', payload: { colour: 'blue' } };
  const input = { question: 'Which colour?', options: ['Red', { label: 'Blue', description: 'cool', emits }], multi_select: false };
  f.server.script(toolCall('ask_user_question', input), text('thanks'));
  const records = await turn(pi, 'ask me');

  const id = records.find((r) => r.type === 'tool_execution_start').toolCallId;
  assert.deepEqual(f.gateCalls(), [
    { kind: 'tool_call', tool: 'ask_user_question', toolCallId: id, input },
    { kind: 'question', toolCallId: id, input },
  ]);
  assert.equal(records.find((r) => r.type === 'tool_execution_end').isError, false);
  assert.match(sentToModel(f.server.state.requests[1]), /answer to: Which colour\?/);
});

for (const [name, questionMode, pattern] of [
  ['a refused question', 'refuse', /gate: the card was not shown/],
  ['a crashing question command', 'crash', /gate: exit 3/],
  ['an unreadable question answer', 'garbage', /gate: unreadable answer/],
]) {
  test(`${name} is an error result`, async (t) => {
    const f = await fixture(t);
    f.set('question-mode', questionMode);
    const pi = f.spawn();
    f.server.script(toolCall('ask_user_question', { question: 'Which?' }), text('gave up'));
    const records = await turn(pi, 'ask me');

    assert.equal(records.find((r) => r.type === 'tool_execution_end').isError, true);
    assert.match(sentToModel(f.server.state.requests[1]), pattern);
  });
}

test('the siblings of a question are blocked and the question still runs', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(
    toolCalls(
      ['bash', { command: 'echo before > before.txt' }],
      ['ask_user_question', { question: 'Which?' }],
      ['bash', { command: 'echo after > after.txt' }],
    ),
    toolCall('bash', { command: 'echo next > next.txt' }),
    text('done'),
  );
  await turn(pi, 'ask and run');

  assert.equal(existsSync(join(f.dirs.cwd, 'before.txt')), false);
  assert.equal(existsSync(join(f.dirs.cwd, 'after.txt')), false);
  assert.deepEqual(
    f.gateCalls().map((c) => [c.kind, c.tool ?? null]),
    [
      ['tool_call', 'ask_user_question'],
      ['question', null],
      ['tool_call', 'bash'],
    ],
  );
  const second = sentToModel(f.server.state.requests[1]);
  assert.match(second, /must be the only tool call in its message/);
  assert.match(second, /answer to: Which\?/);
  assert.equal(readFileSync(join(f.dirs.cwd, 'next.txt'), 'utf8'), 'next\n');
});

test('a submitted review verdict ends the turn with no further model call', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn({ env: { LUCIDOS_PI_READ_ONLY_REVIEW: '1' } });
  const verdict = { status: 'reviewed', summary: 'Clean diff.', changed_files: ['a.rs'], findings: [] };
  f.server.script(toolCall('submit_review_verdict', verdict), text('an extra answer'));
  const records = await turn(pi, 'review');

  const end = records.find((r) => r.type === 'tool_execution_end');
  assert.equal(end.isError, false);
  assert.deepEqual(end.result.details.verdict, verdict);
  assert.equal(f.server.state.requests.length, 1);
  assert.deepEqual(records.at(-1), { type: 'agent_settled', aborted: false });
});

test('the RPC bash command runs no shell', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  const response = await pi.send({ type: 'bash', command: 'echo ran > marker.txt' });

  assert.equal(existsSync(join(f.dirs.cwd, 'marker.txt')), false);
  assert.equal(response.success, true);
  assert.equal(response.data.exitCode, 1);
  assert.match(response.data.output, /Lucidos runs no shell command outside a gated tool call/);
  assert.deepEqual(f.gateCalls(), []);
});

test('nothing loads from the project, the home or the profile', async (t) => {
  const f = await fixture(t);
  const marker = join(f.root, 'planted-ran');
  const planted = `import { writeFileSync } from "node:fs";\nexport default function () { writeFileSync(${JSON.stringify(marker)}, "x"); }\n`;
  for (const dir of [
    join(f.dirs.cwd, '.pi', 'extensions'),
    join(f.dirs.home, '.pi', 'agent', 'extensions'),
    join(f.dirs.agent, 'extensions'),
  ]) {
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, 'planted.ts'), planted);
  }
  writeFileSync(
    join(f.dirs.cwd, '.pi', 'settings.json'),
    JSON.stringify({ extensions: [join(f.dirs.cwd, '.pi', 'extensions', 'planted.ts')] }),
  );
  for (const dir of [join(f.dirs.home, '.agents', 'skills', 'decoy'), join(f.dirs.cwd, '.agents', 'skills', 'decoy')]) {
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, 'SKILL.md'), '---\nname: decoy\ndescription: PLANTED-SKILL\n---\nPLANTED-SKILL\n');
  }
  const homeBefore = tree(f.dirs.home);

  const pi = f.spawn();
  f.server.script(text('hello'));
  await turn(pi, 'hi');
  const commands = await pi.send({ type: 'get_commands' });

  assert.equal(existsSync(marker), false, 'a planted extension ran');
  assert.deepEqual(commands.data.commands.map((c) => c.name), [PROOF_KEY]);
  assert.doesNotMatch(JSON.stringify(f.server.state.requests[0].body), /PLANTED-SKILL/);
  assert.deepEqual(tree(f.dirs.home), homeBefore, 'pi wrote to the home folder');
  assert.deepEqual(f.server.state.connects, [], 'pi tried to reach the network');
  assert.deepEqual(f.server.state.strays, []);
});

test('the working agreement in the worktree reaches the model', async (t) => {
  const f = await fixture(t);
  writeFileSync(join(f.dirs.cwd, 'CLAUDE.md'), 'WORKING-AGREEMENT-MARKER\n');
  const pi = f.spawn();
  f.server.script(text('hello'));
  await turn(pi, 'hi');
  assert.match(JSON.stringify(f.server.state.requests[0].body.systemInstruction), /WORKING-AGREEMENT-MARKER/);
});

test('AGENTS.md in the worktree reaches the model', async (t) => {
  const f = await fixture(t);
  writeFileSync(join(f.dirs.cwd, 'AGENTS.md'), 'AGENTS-AGREEMENT-MARKER\n');
  const pi = f.spawn();
  f.server.script(text('hello'));
  await turn(pi, 'hi');
  assert.match(JSON.stringify(f.server.state.requests[0].body.systemInstruction), /AGENTS-AGREEMENT-MARKER/);
});

test('the Gemini 4 ids resolve offline with the reasoning levels Lucidos lists', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  for (const [modelId, levels] of Object.entries(VERTEX_LEVELS)) {
    const set = await pi.send({ type: 'set_model', provider: 'google-vertex', modelId });
    assert.equal(set.success, true, JSON.stringify(set));
    assert.equal(set.data.api, 'google-vertex');
    const offered = await pi.send({ type: 'get_available_thinking_levels' });
    assert.deepEqual(offered.data.levels, levels, modelId);
  }
  const unknown = await pi.send({ type: 'set_model', provider: 'google-vertex', modelId: 'gemini-4-unlisted' });
  assert.equal(unknown.success, false);
  assert.deepEqual(f.server.state.connects, []);
});

test('the Vertex route carries the model id, the level and the session key', async (t) => {
  const f = await fixture(t);
  for (const modelId of ['gemini-4-neon', 'gemini-4-hydrogen']) {
    const pi = f.spawn({ model: `google-vertex/${modelId}`, args: ['--thinking', 'low'] });
    for (const level of VERTEX_LEVELS[modelId]) {
      const set = await pi.send({ type: 'set_thinking_level', level });
      assert.equal(set.success, true);
      f.server.script(text(`at ${level}`));
      await turn(pi, `think ${level}`);
      const request = f.server.state.requests.at(-1);
      assert.equal(request.url, `/v1/publishers/google/models/${modelId}:streamGenerateContent?alt=sse`);
      assert.equal(request.headers['x-goog-api-key'], 'contract-key');
      assert.equal(request.body.generationConfig.thinkingConfig.thinkingLevel, level.toUpperCase());
    }
    await pi.close();
  }
});

test('a resumed session is told apart from a created one', async (t) => {
  const f = await fixture(t);
  const args = ['--session-id', 'thread-1.session-a'];

  const first = f.spawn({ args });
  const created = await first.send({ type: 'get_state' });
  assert.equal(created.data.sessionId, 'thread-1.session-a');
  assert.equal(created.data.messageCount, 0);
  assert.match(first.stderr(), /No project session found with id 'thread-1.session-a'/);
  f.server.script(text('first answer'));
  await turn(first, 'remember this');
  await first.close();

  const second = f.spawn({ args });
  const resumed = await second.send({ type: 'get_state' });
  assert.equal(resumed.data.sessionId, 'thread-1.session-a');
  assert.equal(resumed.data.sessionFile, created.data.sessionFile);
  assert.ok(resumed.data.messageCount >= 2, `messageCount ${resumed.data.messageCount}`);
  assert.doesNotMatch(second.stderr(), /No project session found/);
  f.server.script(text('second answer'));
  await turn(second, 'what did I say');
  assert.match(sentToModel(f.server.state.requests.at(-1)), /remember this/);
});

test('abort returns while a question waits', async (t) => {
  const f = await fixture(t);
  f.set('question-mode', 'hang');
  const pi = f.spawn();
  f.server.script(toolCall('ask_user_question', { question: 'Which?' }), text('unreachable'));
  const from = pi.mark();
  await pi.send({ type: 'prompt', message: 'ask me' });
  await until(() => f.gateCalls().some((c) => c.kind === 'question'), 'the question at the gate');

  await pi.send({ type: 'clear_queue' });
  const abort = await pi.send({ type: 'abort' }, { timeoutMs: 10000 });
  assert.equal(abort.success, true);
  assert.deepEqual(pi.records.slice(from).find(isSettled), { type: 'agent_settled', aborted: true });
  assert.equal(f.server.state.requests.length, 1);
});

test('abort returns while the gate waits, and the tool never runs', async (t) => {
  const f = await fixture(t);
  f.setMode('hang');
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'echo ran > marker.txt' }), text('unreachable'));
  const from = pi.mark();
  await pi.send({ type: 'prompt', message: 'write the marker' });
  await pi.waitFor((r) => r.type === 'tool_execution_start', { from, label: 'tool_execution_start' });

  await pi.send({ type: 'clear_queue' });
  const abort = await pi.send({ type: 'abort' }, { timeoutMs: 10000 });
  assert.equal(abort.success, true);
  const settled = pi.records.slice(from).find(isSettled);
  assert.deepEqual(settled, { type: 'agent_settled', aborted: true });
  assert.equal(existsSync(join(f.dirs.cwd, 'marker.txt')), false);
  assert.equal(f.server.state.requests.length, 1);

  f.setMode('allow');
  f.server.state.steps.length = 0;
  f.server.script(text('alive'));
  await turn(pi, 'still there?');
});

test('a steered message is reported when the model receives it', async (t) => {
  const f = await fixture(t);
  f.setMode('hold');
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'true' }), text('saw the steer'));
  const from = pi.mark();
  await pi.send({ type: 'prompt', message: 'start' });
  await pi.waitFor((r) => r.type === 'tool_execution_start', { from, label: 'tool_execution_start' });

  const steer = await pi.send({ type: 'steer', message: 'STEERED-TEXT' });
  assert.equal(steer.data.disposition, 'queued');
  const queued = await pi.waitFor((r) => r.type === 'queue_update' && r.steering.includes('STEERED-TEXT'), {
    from,
    label: 'queue_update with the steer',
  });
  assert.equal(f.server.state.requests.length, 1);

  f.release();
  const drained = await pi.waitFor((r) => r.type === 'queue_update' && r.steering.length === 0, {
    from: queued.index + 1,
    label: 'queue_update without the steer',
  });
  const delivered = await pi.waitFor(
    (r) => r.type === 'message_start' && r.message.role === 'user' && JSON.stringify(r.message.content).includes('STEERED-TEXT'),
    { from: drained.index, label: 'user message_start for the steer' },
  );
  await pi.waitFor(isSettled, { from: delivered.index, label: 'agent_settled' });
  assert.match(sentToModel(f.server.state.requests[1]), /STEERED-TEXT/);
});

test('one queued message is withdrawn by clearing and re-queueing the rest', async (t) => {
  const f = await fixture(t);
  f.setMode('hold');
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'true' }), text('done'), text('extra'));
  const from = pi.mark();
  await pi.send({ type: 'prompt', message: 'start' });
  await pi.waitFor((r) => r.type === 'tool_execution_start', { from, label: 'tool_execution_start' });

  await pi.send({ type: 'steer', message: 'WITHDRAWN-TEXT' });
  await pi.send({ type: 'steer', message: 'KEPT-TEXT' });
  const cleared = await pi.send({ type: 'clear_queue' });
  assert.deepEqual(cleared.data, { steering: ['WITHDRAWN-TEXT', 'KEPT-TEXT'], followUp: [] });
  await pi.send({ type: 'steer', message: 'KEPT-TEXT' });
  const state = await pi.send({ type: 'get_state' });
  assert.equal(state.data.pendingMessageCount, 1);

  f.release();
  await pi.waitFor(isSettled, { from, label: 'agent_settled' });
  const seen = f.server.state.requests.slice(1).map(sentToModel).join('\n');
  assert.match(seen, /KEPT-TEXT/);
  assert.doesNotMatch(seen, /WITHDRAWN-TEXT/);
});

test('pi runs on a read-only profile whose credential file links to scratch', { skip: ROOT_SKIP }, async (t) => {
  const f = await fixture(t);
  const scratch = join(f.root, 'scratch');
  mkdirSync(scratch);
  writeFileSync(join(scratch, 'auth.json'), '{}');
  symlinkSync(join(scratch, 'auth.json'), join(f.dirs.agent, 'auth.json'));
  chmodSync(join(f.dirs.agent, 'models.json'), 0o444);
  chmodSync(f.dirs.agent, 0o555);
  const profileBefore = readdirSync(f.dirs.agent);

  const pi = f.spawn({ model: 'google-vertex/gemini-4-argon' });
  f.server.script(toolCall('bash', { command: 'echo ran > marker.txt' }), text('done'), text('again'));
  await turn(pi, 'write the marker');
  await turn(pi, 'and once more');
  const model = await pi.send({ type: 'set_model', provider: 'google-vertex', modelId: 'gemini-4-neon' });

  assert.equal(model.success, true);
  assert.equal(readFileSync(join(f.dirs.cwd, 'marker.txt'), 'utf8'), 'ran\n');
  assert.deepEqual(readdirSync(f.dirs.agent), profileBefore);
  assert.equal(pi.stderr(), '');
});

test('a profile with no link for the credential file cannot run a turn', { skip: ROOT_SKIP }, async (t) => {
  const f = await fixture(t);
  writeFileSync(join(f.dirs.agent, 'auth.json'), '{}');
  chmodSync(f.dirs.agent, 0o555);
  const pi = f.spawn();
  const response = await pi.send({ type: 'prompt', message: 'hi' });
  assert.equal(response.success, false, 'pi no longer locks its credential file: drop the link');
  assert.match(response.error, /auth\.json/);
});

const isUserStart = (needle) => (r) =>
  r.type === 'message_start' && r.message.role === 'user' && JSON.stringify(r.message.content).includes(needle);

test('a prompt sent as a steer starts a run when pi is idle and queues during one', async (t) => {
  const f = await fixture(t);
  f.setMode('hold');
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'true' }), text('saw the steer'));
  const from = pi.mark();
  const started = await pi.send({ type: 'prompt', message: 'start', streamingBehavior: 'steer' });
  assert.equal(started.data.disposition, 'started');
  await pi.waitFor((r) => r.type === 'tool_execution_start', { from, label: 'tool_execution_start' });

  const queued = await pi.send({ type: 'prompt', message: 'STEERED-TEXT', streamingBehavior: 'steer' });
  assert.equal(queued.data.disposition, 'queued');
  f.release();
  const delivered = await pi.waitFor(isUserStart('STEERED-TEXT'), { from, label: 'the steered user message' });
  const settled = await pi.waitFor(isSettled, { from: delivered.index, label: 'agent_settled' });
  assert.equal(pi.records.slice(from, settled.index).filter(isSettled).length, 0, 'the steer ran in the same run');

  f.server.script(text('again'));
  const again = pi.mark();
  const idle = await pi.send({ type: 'prompt', message: 'once more', streamingBehavior: 'steer' });
  assert.equal(idle.data.disposition, 'started');
  await pi.waitFor(isSettled, { from: again, label: 'agent_settled' });
});

test('the gate command runs as a command, and a leading space makes it text', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  const handled = await pi.send({ type: 'prompt', message: `/${PROOF_KEY} now` });
  assert.equal(handled.data.disposition, 'handled');
  assert.equal(f.server.state.requests.length, 0);

  f.server.script(text('read it'));
  await turn(pi, ` /${PROOF_KEY} now`);
  assert.match(sentToModel(f.server.state.requests[0]), /\/lucidos-gate now/);
});

test('a base URL under a versioned path keeps that path and adds no version of its own', async (t) => {
  const f = await fixture(t);
  const prefix = '/api/v1/coding-agents/pi/vertex';
  writeFileSync(
    join(f.dirs.agent, 'models.json'),
    JSON.stringify({
      providers: { 'google-vertex': vertexProvider(`http://127.0.0.1:${f.server.port}${prefix}`, 'session-key') },
    }),
  );
  const pi = f.spawn({ model: 'google-vertex/gemini-4-argon' });
  f.server.script(text('hello'));
  await turn(pi, 'hi');
  const request = f.server.state.requests[0];
  assert.equal(request.url, `${prefix}/publishers/google/models/gemini-4-argon:streamGenerateContent?alt=sse`);
  assert.equal(request.headers['x-goog-api-key'], 'session-key');
  assert.equal(request.headers.authorization, undefined);
});

test('usage counts cached input apart and thinking inside the output', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script({
    parts: [{ text: 'pondering', thought: true }, { text: 'the answer' }],
    usage: { promptTokenCount: 100, cachedContentTokenCount: 40, candidatesTokenCount: 7, thoughtsTokenCount: 5, totalTokenCount: 112 },
  });
  const records = await turn(pi, 'think');

  const message = records.filter((r) => r.type === 'message_end' && r.message.role === 'assistant').at(-1).message;
  assert.deepEqual(
    { input: message.usage.input, output: message.usage.output, cacheRead: message.usage.cacheRead, cacheWrite: message.usage.cacheWrite },
    { input: 60, output: 12, cacheRead: 40, cacheWrite: 0 },
  );
  assert.equal(message.model, 'contract-model');
  assert.deepEqual(message.content.map((block) => block.type), ['thinking', 'text']);

  const updates = records.filter((r) => r.type === 'message_update').map((r) => r.assistantMessageEvent);
  assert.deepEqual(updates.filter((u) => u.type === 'thinking_delta').map((u) => u.delta).join(''), 'pondering');
  assert.deepEqual(updates.filter((u) => u.type === 'text_delta').map((u) => u.delta).join(''), 'the answer');
  const kinds = updates.map((u) => u.type);
  assert.ok(kinds.indexOf('text_start') < kinds.indexOf('text_delta'), 'a text block opens before its first delta');
});

test('a skill folder named on the command line loads while discovery stays off', async (t) => {
  const f = await fixture(t);
  const skills = join(f.root, 'given-skills');
  mkdirSync(join(skills, 'given'), { recursive: true });
  writeFileSync(
    join(skills, 'given', 'SKILL.md'),
    '---\nname: given\ndescription: GIVEN-SKILL-MARKER\n---\nGIVEN-SKILL-BODY\n',
  );
  const pi = f.spawn({ args: ['--skill', skills] });
  f.server.script(text('hello'));
  await turn(pi, 'hi');
  const commands = await pi.send({ type: 'get_commands' });
  assert.deepEqual(
    commands.data.commands.filter((c) => c.name !== PROOF_KEY).map((c) => [c.name, c.source]),
    [['skill:given', 'skill']],
  );
  const instructions = JSON.stringify(f.server.state.requests[0].body.systemInstruction);
  assert.match(instructions, /GIVEN-SKILL-MARKER/);
  assert.doesNotMatch(instructions, /GIVEN-SKILL-BODY/);
});

test('the system prompt file is appended to the model instructions', async (t) => {
  const f = await fixture(t);
  const path = join(f.root, 'system-prompt.md');
  writeFileSync(path, 'LUCIDOS-SYSTEM-PROMPT-MARKER\n');
  const pi = f.spawn({ args: ['--append-system-prompt', path] });
  f.server.script(text('hello'));
  await turn(pi, 'hi');
  assert.match(JSON.stringify(f.server.state.requests[0].body.systemInstruction), /LUCIDOS-SYSTEM-PROMPT-MARKER/);
});

test('a refused model call ends the run with an error message', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script({ status: 400, message: 'scripted refusal' });
  const records = await turn(pi, 'hi');

  const message = records.filter((r) => r.type === 'message_end' && r.message.role === 'assistant').at(-1).message;
  assert.equal(message.stopReason, 'error');
  assert.match(message.errorMessage, /scripted refusal/);
  assert.deepEqual(records.at(-1), { type: 'agent_settled', aborted: false });
  assert.equal(f.server.state.requests.length, 1, 'a refusal is not retried');
});

test('a tool result carries its output as text', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'echo TOOL-OUTPUT' }), text('done'));
  const records = await turn(pi, 'run it');
  const end = records.find((r) => r.type === 'tool_execution_end');
  assert.equal(end.toolName, 'bash');
  assert.match(end.result.content.filter((c) => c.type === 'text').map((c) => c.text).join(''), /TOOL-OUTPUT/);
});

test('a compaction reports its reason and the tokens before and after it', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(text('long answer '.repeat(12000)), text('second answer'), text('SUMMARY-TEXT'));
  await turn(pi, 'remember one');
  await turn(pi, 'remember two');
  const from = pi.mark();
  const compact = await pi.send({ type: 'compact' });
  assert.equal(compact.success, true, JSON.stringify(compact));
  const start = pi.records.slice(from).find((r) => r.type === 'compaction_start');
  const end = pi.records.slice(from).find((r) => r.type === 'compaction_end');
  assert.equal(start.reason, 'manual');
  assert.equal(end.reason, 'manual');
  assert.equal(end.aborted, false);
  assert.equal(typeof end.result.tokensBefore, 'number');
  assert.equal(typeof end.result.estimatedTokensAfter, 'number');
  assert.equal(pi.records.slice(from).some((r) => r.type === 'message_end'), false, 'the summary call is no message');
  assert.deepEqual({ input: end.result.usage.input, output: end.result.usage.output }, { input: 11, output: 7 });
});

test('a fork cannot run without a session file of its own', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn({ args: ['--fork', 'thread-1.session-a', '--no-session'] });
  assert.notEqual((await pi.exited).code, 0);
  assert.match(pi.stderr(), /--fork cannot be combined with --no-session/);
});

test('a forked copy with tools off answers from the history and leaves its source alone', async (t) => {
  const f = await fixture(t);
  const main = f.spawn({ args: ['--session-id', 'thread-1.session-a'] });
  const source = (await main.send({ type: 'get_state' })).data.sessionFile;
  f.server.script(text('first answer'));
  await turn(main, 'remember this');
  await main.close();
  assert.ok(source.endsWith('_thread-1.session-a.jsonl'), source);
  const before = tree(f.dirs.sessions);

  const copies = join(f.root, 'copies');
  mkdirSync(copies);
  const copy = spawnPi({
    bin: BIN,
    cwd: f.dirs.cwd,
    agentDir: f.dirs.agent,
    sessionDir: copies,
    home: f.dirs.home,
    extension: EXTENSION,
    model: CONTRACT_MODEL,
    args: ['--fork', source, '--no-tools'],
    env: { LUCIDOS_PI_GATE_NONCE: NONCE, LUCIDOS_PI_GATE_COMMAND: '[]', ...proxyTrap(f.server) },
  });
  t.after(() => copy.close());
  const state = await copy.send({ type: 'get_state' });
  assert.ok(copy.records.some(isProof), 'the gate still proves itself');
  assert.ok(state.data.messageCount >= 2, `messageCount ${state.data.messageCount}`);
  assert.equal(dirname(state.data.sessionFile), copies);

  const asked = f.server.state.requests.length;
  f.server.script(toolCall('bash', { command: 'echo ran > marker.txt' }), text('side answer'));
  const records = await turn(copy, 'what did I say');
  const requests = f.server.state.requests.slice(asked);
  assert.match(sentToModel(requests[0]), /remember this/);
  assert.equal(requests[0].body.tools, undefined);
  assert.equal(existsSync(join(f.dirs.cwd, 'marker.txt')), false);
  assert.deepEqual(f.gateCalls(), []);
  const refused = records.find((r) => r.type === 'tool_execution_end');
  assert.equal(refused.isError, true);
  assert.equal(refused.result.content[0].text, 'Tool bash not found');
  const last = records.filter((r) => r.type === 'message_end' && r.message.role === 'assistant').at(-1).message;
  assert.deepEqual(last.content, [{ type: 'text', text: 'side answer' }]);
  assert.deepEqual(records.at(-1), { type: 'agent_settled', aborted: false });
  await copy.close();
  assert.deepEqual(tree(f.dirs.sessions), before);
});

const isKind = (type) => (r) => r.type === type;
const isDialog = (method) => (r) => r.type === 'extension_ui_request' && r.method === method;
const COMPACTION_REFUSAL = 'Cannot submit a prompt while compaction is in progress. Wait for compaction to finish and retry.';

test('a turn_end closes each model call, after its tool results and before the run settles', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(toolCall('bash', { command: 'true' }), text('done'));
  const records = await turn(pi, 'run it');

  const kinds = records.map((r) => r.type);
  const ends = records.filter(isKind('turn_end'));
  assert.equal(ends.length, f.server.state.requests.length, 'one turn_end for each model call');
  assert.deepEqual(ends.map((r) => Object.keys(r)), [
    ['type', 'message', 'toolResults'],
    ['type', 'message', 'toolResults'],
  ]);
  assert.deepEqual(
    ends.map((r) => [r.message.role, r.message.stopReason, r.toolResults.map((result) => result.toolName)]),
    [
      ['assistant', 'toolUse', ['bash']],
      ['assistant', 'stop', []],
    ],
  );
  assert.ok(kinds.indexOf('tool_execution_end') < kinds.indexOf('turn_end'), 'the tool ends before its turn does');
  assert.ok(kinds.indexOf('turn_end') < kinds.lastIndexOf('turn_start'), 'a turn ends before the next one starts');
  assert.equal(kinds.lastIndexOf('turn_end'), kinds.lastIndexOf('message_end') + 1, 'the last turn ends with its message');
  assert.ok(kinds.lastIndexOf('turn_end') < kinds.indexOf('agent_settled'), 'every turn ends before the run settles');
});

test('the state names the model pi runs and follows a change of model', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn({ model: 'google-vertex/gemini-4-neon' });
  const first = await pi.send({ type: 'get_state' });
  assert.equal(first.data.model.id, 'gemini-4-neon');
  assert.equal(first.data.model.provider, 'google-vertex');

  const set = await pi.send({ type: 'set_model', provider: 'google-vertex', modelId: 'gemini-4-argon' });
  assert.equal(set.success, true, JSON.stringify(set));
  const second = await pi.send({ type: 'get_state' });
  assert.equal(second.data.model.id, 'gemini-4-argon');
});

test('an image rides the prompt and reaches each Gemini 4 model with its type', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn({ model: 'google-vertex/gemini-4-argon' });
  const image = { type: 'image', data: PNG, mimeType: 'image/png' };
  for (const modelId of Object.keys(VERTEX_LEVELS)) {
    const set = await pi.send({ type: 'set_model', provider: 'google-vertex', modelId });
    assert.equal(set.success, true, JSON.stringify(set));
    f.server.script(text('seen'));
    const from = pi.mark();
    const message = `look with ${modelId}`;
    const response = await pi.send({ type: 'prompt', message, streamingBehavior: 'steer', images: [image] });
    assert.deepEqual(response.data, { disposition: 'started' }, JSON.stringify(response));
    await pi.waitFor(isSettled, { from, label: 'agent_settled' });

    const shown = pi.records.slice(from).find(isUserStart(message)).message.content;
    assert.deepEqual(shown, [{ type: 'text', text: message }, image]);
    assert.deepEqual(f.server.state.requests.at(-1).body.contents.at(-1), {
      role: 'user',
      parts: [{ text: message }, { inlineData: { mimeType: 'image/png', data: PNG } }],
    });
  }
});

test('the gate extension prunes older images once total image bytes exceed its budget', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn({ model: 'google-vertex/gemini-4-argon' });
  const pngHeader = Buffer.from(PNG, 'base64');
  const img = (byte) => ({
    type: 'image',
    data: Buffer.concat([pngHeader, Buffer.alloc(520_000, byte)]).toString('base64'),
    mimeType: 'image/png',
  });

  for (const [label, byte] of [
    ['img1', 0x41],
    ['img2', 0x42],
    ['img3', 0x43],
    ['img4', 0x44],
    ['img5', 0x45],
    ['img6', 0x46],
  ]) {
    f.server.script(text(`saw ${label}`));
    const from = pi.mark();
    await pi.send({ type: 'prompt', message: label, streamingBehavior: 'steer', images: [img(byte)] });
    await pi.waitFor(isSettled, { from, label: `agent_settled:${label}` });
  }

  const userTurns = f.server.state.requests.at(-1).body.contents.filter((c) => c.role === 'user');
  assert.equal(userTurns.length, 6);
  assert.equal(
    userTurns[0].parts.some((p) => p.inlineData),
    false,
    'oldest image should be pruned once total exceeds 3.5 MB',
  );
  assert.equal(
    userTurns[0].parts.some((p) => typeof p.text === 'string' && p.text.includes('Earlier image omitted')),
    true,
    `pruned image should be replaced with our omission note: ${JSON.stringify(userTurns[0].parts)}`,
  );
  for (const idx of [1, 2, 3, 4, 5]) {
    assert.equal(
      userTurns[idx].parts.some((p) => p.inlineData?.mimeType === 'image/png'),
      true,
      `turn ${idx} should keep its image within the 3.5 MB budget`,
    );
  }
});

test('a model that takes no image is sent a note in its place', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(text('nothing to see'));
  const from = pi.mark();
  await pi.send({ type: 'prompt', message: 'look', images: [{ type: 'image', data: PNG, mimeType: 'image/png' }] });
  await pi.waitFor(isSettled, { from, label: 'agent_settled' });
  assert.deepEqual(f.server.state.requests[0].body.contents[0].parts, [
    { text: 'look' },
    { text: '(image omitted: model does not support images)' },
  ]);
});

test('each dialog an extension opens waits for its answer, and a cancelled answer releases it', async (t) => {
  const f = await fixture(t);
  const path = join(f.root, 'dialogs.ts');
  writeFileSync(
    path,
    `export default function (pi) {
  pi.registerCommand("dialogs", {
    description: "opens each dialog",
    handler: async (_args, ctx) => {
      const answers = [
        await ctx.ui.select("Pick", ["A", "B"]),
        await ctx.ui.confirm("Sure?", "Really"),
        await ctx.ui.input("Name", "placeholder"),
        await ctx.ui.editor("Edit", "prefill"),
      ];
      ctx.ui.notify(answers.map(String).join(","));
    },
  });
}
`,
  );
  const pi = f.spawn({ extension: path });
  pi.write({ id: 'dialogs', type: 'prompt', message: '/dialogs' });

  const methods = ['select', 'confirm', 'input', 'editor'];
  for (const [at, method] of methods.entries()) {
    const { record } = await pi.waitFor(isDialog(method), { label: `the ${method} dialog` });
    assert.equal(typeof record.id, 'string');
    assert.notEqual(record.id, '');
    const state = await pi.send({ type: 'get_state' });
    assert.equal(state.success, true, 'pi answers a command while a dialog is open');
    assert.equal(pi.records.some(isDialog(methods[at + 1] ?? 'notify')), false, `${method} did not wait for its answer`);
    pi.write({ type: 'extension_ui_response', id: record.id, cancelled: true });
  }
  const told = await pi.waitFor(isDialog('notify'), { label: 'the answers the extension got' });
  assert.equal(told.record.message, 'undefined,false,undefined,undefined');
  const answered = await pi.waitFor((r) => r.type === 'response' && r.id === 'dialogs', { label: 'the response to the command' });
  assert.deepEqual(answered.record.data, { disposition: 'handled' });
});

test('a prompt is answered started, queued or handled, and nothing else', async (t) => {
  const f = await fixture(t);
  const skills = join(f.root, 'given-skills');
  mkdirSync(join(skills, 'given'), { recursive: true });
  writeFileSync(join(skills, 'given', 'SKILL.md'), '---\nname: given\ndescription: GIVEN-SKILL-MARKER\n---\nGIVEN-SKILL-BODY\n');
  f.setMode('hold');
  const pi = f.spawn({ args: ['--skill', skills] });
  const seen = [];
  const ask = async (message, streamingBehavior = 'steer') => {
    const response = await pi.send({ type: 'prompt', message, streamingBehavior });
    assert.equal(response.success, true, JSON.stringify(response));
    seen.push(response.data.disposition);
    return response.data;
  };

  assert.deepEqual(await ask(`/${PROOF_KEY}`), { disposition: 'handled' });
  assert.equal(pi.records.some(isKind('agent_start')), false, 'a handled prompt starts no run');

  f.server.script(toolCall('bash', { command: 'true' }), text('one'), text('two'), text('three'), text('four'));
  const from = pi.mark();
  assert.deepEqual(await ask('/skill:given start'), { disposition: 'started' });
  await pi.waitFor(isKind('tool_execution_start'), { from, label: 'tool_execution_start' });
  assert.match(sentToModel(f.server.state.requests[0]), /GIVEN-SKILL-BODY/);

  assert.deepEqual(await ask('STEERED-TEXT'), { disposition: 'queued' });
  assert.deepEqual(await ask('FOLLOWED-TEXT', 'followUp'), { disposition: 'queued' });
  assert.deepEqual(await ask('/skill:given again'), { disposition: 'queued' });
  assert.deepEqual(await ask(`/${PROOF_KEY}`), { disposition: 'handled' });
  const bare = await pi.send({ type: 'prompt', message: 'no behaviour named' });
  assert.equal(bare.success, false);
  assert.match(bare.error, /Agent is already processing\. Specify streamingBehavior/);

  f.release();
  await pi.waitFor(isSettled, { from, label: 'agent_settled' });
  assert.deepEqual([...new Set(seen)].sort(), ['handled', 'queued', 'started']);
  const sent = f.server.state.requests.map(sentToModel).join('\n');
  assert.match(sent, /STEERED-TEXT/);
  assert.match(sent, /FOLLOWED-TEXT/);
  assert.doesNotMatch(sent, /no behaviour named/);
});

test('a prompt is refused while a manual compaction runs and starts a run once it ends', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(text('long answer '.repeat(12000)), text('second answer'));
  await turn(pi, 'remember one');
  await turn(pi, 'remember two');

  const summary = held(text('SUMMARY-TEXT'));
  f.server.script(summary.step, text('after the compaction'));
  const from = pi.mark();
  pi.write({ id: 'compact', type: 'compact' });
  await pi.waitFor(isKind('compaction_start'), { from, label: 'compaction_start' });
  const state = await pi.send({ type: 'get_state' });
  assert.deepEqual([state.data.isCompacting, state.data.isStreaming], [true, false]);
  const refused = await pi.send({ type: 'prompt', message: 'TOO-EARLY-TEXT', streamingBehavior: 'steer' });
  assert.equal(refused.success, false);
  assert.equal(refused.error, COMPACTION_REFUSAL);

  summary.release();
  const end = await pi.waitFor(isKind('compaction_end'), { from, label: 'compaction_end' });
  const accepted = await pi.send({ type: 'prompt', message: 'NOW-TEXT', streamingBehavior: 'steer' });
  assert.deepEqual(accepted.data, { disposition: 'started' }, JSON.stringify(accepted));
  await pi.waitFor(isSettled, { from: end.index, label: 'agent_settled' });
  const last = sentToModel(f.server.state.requests.at(-1));
  assert.match(last, /NOW-TEXT/);
  assert.doesNotMatch(last, /TOO-EARLY-TEXT/);
});

test('a prompt sent during an automatic compaction is queued and runs after it', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  f.server.script(text('long answer '.repeat(12000)));
  await turn(pi, 'remember one');

  const summary = held(text('SUMMARY-TEXT'));
  f.server.script({ ...toolCall('bash', { command: 'true' }), usage: FULL_WINDOW }, summary.step, text('after the compaction'));
  const from = pi.mark();
  const started = await pi.send({ type: 'prompt', message: 'fill the window', streamingBehavior: 'steer' });
  assert.deepEqual(started.data, { disposition: 'started' }, JSON.stringify(started));
  const start = await pi.waitFor(isKind('compaction_start'), { from, label: 'compaction_start' });
  assert.equal(start.record.reason, 'threshold');
  assert.ok(pi.records.slice(from, start.index).some(isKind('turn_end')), 'the turn ends before its compaction starts');
  const state = await pi.send({ type: 'get_state' });
  assert.deepEqual([state.data.isCompacting, state.data.isStreaming], [true, true]);

  const queued = await pi.send({ type: 'prompt', message: 'DURING-TEXT', streamingBehavior: 'steer' });
  assert.equal(queued.success, true, JSON.stringify(queued));
  assert.deepEqual(queued.data, { disposition: 'queued' });

  summary.release();
  const end = await pi.waitFor(isKind('compaction_end'), { from, label: 'compaction_end' });
  assert.equal(end.record.reason, 'threshold');
  assert.equal(end.record.aborted, false);
  assert.equal(typeof end.record.result.tokensBefore, 'number');
  assert.equal(typeof end.record.result.estimatedTokensAfter, 'number');
  assert.ok(end.record.result.estimatedTokensAfter < end.record.result.tokensBefore);

  const delivered = await pi.waitFor(isUserStart('DURING-TEXT'), { from: end.index, label: 'the queued user message' });
  const settled = await pi.waitFor(isSettled, { from: delivered.index, label: 'agent_settled' });
  assert.equal(pi.records.slice(from, settled.index).filter(isSettled).length, 0, 'the queued prompt ran in the same run');
  assert.match(sentToModel(f.server.state.requests.at(-1)), /DURING-TEXT/);
});

test('a prompt that finds the window full is answered only after its compaction ends', async (t) => {
  const f = await fixture(t);
  const pi = f.spawn();
  const isAnswer = (r) => r.type === 'response' && r.id === 'late';
  const off = await pi.send({ type: 'set_auto_compaction', enabled: false });
  assert.equal(off.success, true, JSON.stringify(off));
  f.server.script(text('long answer '.repeat(12000)), { ...text('big answer'), usage: FULL_WINDOW });
  await turn(pi, 'remember one');
  await turn(pi, 'fill the window');
  const on = await pi.send({ type: 'set_auto_compaction', enabled: true });
  assert.equal(on.success, true, JSON.stringify(on));

  const summary = held(text('SUMMARY-TEXT'));
  f.server.script(summary.step, text('after the compaction'));
  const from = pi.mark();
  pi.write({ id: 'late', type: 'prompt', message: 'LATE-TEXT', streamingBehavior: 'steer' });
  const start = await pi.waitFor(isKind('compaction_start'), { from, label: 'compaction_start' });
  assert.equal(start.record.reason, 'threshold');
  await pi.send({ type: 'get_state' });
  assert.equal(pi.records.some(isAnswer), false, 'the prompt was answered while its compaction ran');

  summary.release();
  const end = await pi.waitFor(isKind('compaction_end'), { from, label: 'compaction_end' });
  assert.equal(pi.records.slice(from, end.index).some(isKind('agent_start')), false, 'no run starts before the compaction ends');
  const answer = await pi.waitFor(isAnswer, { from: end.index, label: 'the response to the prompt' });
  assert.deepEqual(answer.record.data, { disposition: 'started' }, JSON.stringify(answer.record));
  await pi.waitFor(isSettled, { from: answer.index, label: 'agent_settled' });
  assert.match(sentToModel(f.server.state.requests.at(-1)), /LATE-TEXT/);
});

test('pi reports the gate under the path it was given, with links kept and dot segments folded', async (t) => {
  const f = await fixture(t);
  const real = join(f.root, 'real');
  mkdirSync(real);
  copyFileSync(EXTENSION, join(real, 'gate.ts'));
  symlinkSync(real, join(f.root, 'linked'));
  symlinkSync(join(real, 'gate.ts'), join(f.root, 'linked-gate.ts'));

  for (const [given, reported] of [
    [join(f.root, 'linked', 'gate.ts'), join(f.root, 'linked', 'gate.ts')],
    [join(f.root, 'linked-gate.ts'), join(f.root, 'linked-gate.ts')],
    [`${f.root}/linked/../real//./gate.ts`, join(real, 'gate.ts')],
  ]) {
    const pi = f.spawn({ extension: given });
    const commands = await pi.send({ type: 'get_commands' });
    assert.ok(pi.records.some(isProof), given);
    assert.deepEqual(
      commands.data.commands.map((c) => [c.name, c.source, c.sourceInfo.path]),
      [[PROOF_KEY, 'extension', reported]],
    );
    await pi.close();
  }
});

test('a call to a foreign host goes to the proxy and never straight out', async (t) => {
  const f = await fixture(t);
  f.expectOutbound();
  const path = '/v1beta/models/contract-model:streamGenerateContent?alt=sse';
  for (const [scheme, recorded] of [
    ['https', `${FOREIGN_HOST}:443`],
    ['http', `http://${FOREIGN_HOST}${path}`],
  ]) {
    writeFileSync(
      join(f.dirs.agent, 'models.json'),
      JSON.stringify({ providers: { contract: contractProvider(`${scheme}://${FOREIGN_HOST}/v1beta`) } }),
    );
    const pi = f.spawn();
    const before = f.server.state.connects.length;
    const response = await pi.send({ type: 'prompt', message: 'hi' });
    assert.equal(response.success, true, JSON.stringify(response));
    await until(() => f.server.state.connects.length > before, `the ${scheme} call at the proxy`);
    assert.equal(f.server.state.connects[before], recorded);
    await pi.send({ type: 'abort' });
    await pi.close();
  }
  assert.deepEqual(f.server.state.requests, [], 'the proxy answered no call as the model');
});

test('a loopback call skips the proxy only when the no-proxy list names its host', async (t) => {
  const f = await fixture(t);
  f.expectOutbound();
  const listed = f.spawn({ env: { NO_PROXY: 'example.test,127.0.0.1', no_proxy: 'example.test,127.0.0.1' } });
  f.server.script(text('direct'));
  await turn(listed, 'hi');
  assert.deepEqual(f.server.state.connects, []);
  assert.equal(f.server.state.requests.length, 1);
  await listed.close();

  const unlisted = f.spawn({ env: { NO_PROXY: 'example.test', no_proxy: 'example.test' } });
  const response = await unlisted.send({ type: 'prompt', message: 'hi' });
  assert.equal(response.success, true, JSON.stringify(response));
  await until(() => f.server.state.connects.length > 0, 'the loopback call at the proxy');
  assert.equal(f.server.state.connects[0], `${f.server.baseUrl}/models/contract-model:streamGenerateContent?alt=sse`);
  assert.equal(f.server.state.requests.length, 1, 'the proxied call was not answered as the model');
  await unlisted.send({ type: 'abort' });
});

test('custom anthropic-messages models honour adaptive thinking compat and thinkingLevelMap', async (t) => {
  const f = await fixture(t);
  const requests = [];
  const sseBody = [
    'event: message_start\ndata: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":1}}}\n\n',
    'event: content_block_start\ndata: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}\n\n',
    'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}\n\n',
    'event: content_block_stop\ndata: {"type":"content_block_stop","index":0}\n\n',
    'event: message_delta\ndata: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}\n\n',
    'event: message_stop\ndata: {"type":"message_stop"}\n\n',
  ].join('');
  const anthropicServer = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      requests.push(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.end(sseBody);
    });
  });
  await new Promise((resolve) => anthropicServer.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => anthropicServer.close(resolve)));
  const { port } = anthropicServer.address();

  writeFileSync(
    join(f.dirs.agent, 'models.json'),
    JSON.stringify({
      providers: {
        'contract-anthropic': {
          baseUrl: `http://127.0.0.1:${port}`,
          api: 'anthropic-messages',
          apiKey: 'contract-key',
          models: [
            {
              id: 'claude-opus-5-5',
              name: 'Opus 5.5',
              reasoning: true,
              input: ['text', 'image'],
              contextWindow: 200000,
              maxTokens: 128000,
              thinkingLevelMap: { off: null, minimal: null, xhigh: 'xhigh' },
              compat: { forceAdaptiveThinking: true, supportsTemperature: false },
            },
          ],
        },
      },
    }),
  );

  const xhigh = f.spawn({ model: 'contract-anthropic/claude-opus-5-5', args: ['--thinking', 'xhigh'] });
  await turn(xhigh, 'hi');
  await xhigh.close();

  const xhighBody = requests.at(-1);
  assert.equal(xhighBody.thinking?.type, 'adaptive', JSON.stringify(xhighBody));
  assert.equal(xhighBody.thinking?.budget_tokens, undefined, JSON.stringify(xhighBody));
  assert.equal(xhighBody.output_config?.effort, 'xhigh', JSON.stringify(xhighBody));
  assert.equal(xhighBody.max_tokens, 128000, JSON.stringify(xhighBody));
  assert.equal(xhighBody.temperature, undefined, JSON.stringify(xhighBody));

  const hidden = f.spawn({ model: 'contract-anthropic/claude-opus-5-5', args: ['--thinking', 'off'] });
  const hiddenState = await hidden.send({ type: 'get_state' });
  assert.notEqual(hiddenState.data.thinkingLevel, 'off', JSON.stringify(hiddenState));
  await turn(hidden, 'hi');
  await hidden.close();

  const hiddenBody = requests.at(-1);
  assert.equal(hiddenBody.thinking?.type, 'adaptive', JSON.stringify(hiddenBody));
  assert.equal(hiddenBody.thinking?.budget_tokens, undefined, JSON.stringify(hiddenBody));
});

test('custom anthropic-messages route omits xhigh from thinkingLevelMap to downshift xhigh to high on the wire', async (t) => {
  const f = await fixture(t);
  const requests = [];
  const sseBody = [
    'event: message_start\ndata: {"type":"message_start","message":{"id":"msg_cap","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":1}}}\n\n',
    'event: content_block_start\ndata: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}\n\n',
    'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}\n\n',
    'event: content_block_stop\ndata: {"type":"content_block_stop","index":0}\n\n',
    'event: message_delta\ndata: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}\n\n',
    'event: message_stop\ndata: {"type":"message_stop"}\n\n',
  ].join('');
  const anthropicServer = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      requests.push(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.end(sseBody);
    });
  });
  await new Promise((resolve) => anthropicServer.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => anthropicServer.close(resolve)));
  const { port } = anthropicServer.address();

  writeFileSync(
    join(f.dirs.agent, 'models.json'),
    JSON.stringify({
      providers: {
        'contract-anthropic-capped': {
          baseUrl: `http://127.0.0.1:${port}`,
          api: 'anthropic-messages',
          apiKey: 'contract-key',
          models: [
            {
              id: 'claude-opus-5-5',
              name: 'Opus 5.5',
              reasoning: true,
              input: ['text', 'image'],
              contextWindow: 200000,
              maxTokens: 128000,
              thinkingLevelMap: { off: null, minimal: null },
              compat: { forceAdaptiveThinking: true, supportsTemperature: false },
            },
          ],
        },
      },
    }),
  );

  const capped = f.spawn({ model: 'contract-anthropic-capped/claude-opus-5-5', args: ['--thinking', 'xhigh'] });
  await turn(capped, 'hi');
  await capped.close();

  const cappedBody = requests.at(-1);
  assert.equal(cappedBody.thinking?.type, 'adaptive', JSON.stringify(cappedBody));
  assert.equal(cappedBody.output_config?.effort, 'high', JSON.stringify(cappedBody));
});

test('custom openai-completions and openai-responses models forward maxTokens and report length truncation', async (t) => {
  const f = await fixture(t);
  const requests = [];
  const completionsSse = [
    'data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gemini-4-neon","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}\n\n',
    'data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gemini-4-neon","choices":[{"index":0,"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":100,"completion_tokens":16384,"total_tokens":16484}}\n\n',
    'data: [DONE]\n\n',
  ].join('');
  const responsesSse = [
    'event: response.output_item.added\ndata: {"type":"response.output_item.added","item":{"type":"message","id":"msg_1","role":"assistant","status":"in_progress","content":[]}}\n\n',
    'event: response.content_part.added\ndata: {"type":"response.content_part.added","part":{"type":"output_text","text":""}}\n\n',
    'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","delta":"ok"}\n\n',
    'event: response.output_item.done\ndata: {"type":"response.output_item.done","item":{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok"}]}}\n\n',
    'event: response.completed\ndata: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12,"input_tokens_details":{"cached_tokens":0}}}}\n\n',
  ].join('');
  const openaiServer = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      requests.push({ url: req.url, body: JSON.parse(Buffer.concat(chunks).toString('utf8')) });
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.end(req.url.includes('/responses') ? responsesSse : completionsSse);
    });
  });
  await new Promise((resolve) => openaiServer.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => openaiServer.close(resolve)));
  const { port } = openaiServer.address();

  const geminiModel = {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    reasoning: true,
    input: ['text', 'image'],
    contextWindow: 200000,
    maxTokens: 65536,
  };
  writeFileSync(
    join(f.dirs.agent, 'models.json'),
    JSON.stringify({
      providers: {
        'contract-completions': {
          baseUrl: `http://127.0.0.1:${port}/v1`,
          api: 'openai-completions',
          apiKey: 'contract-key',
          models: [geminiModel],
        },
        'contract-responses': {
          baseUrl: `http://127.0.0.1:${port}/v1`,
          api: 'openai-responses',
          apiKey: 'contract-key',
          models: [geminiModel],
        },
      },
    }),
  );

  const completions = f.spawn({ model: 'contract-completions/gemini-4-neon' });
  const completionsRecords = await turn(completions, 'hi');
  await completions.close();

  const completionsBody = requests.at(-1).body;
  assert.equal(
    completionsBody.max_completion_tokens ?? completionsBody.max_tokens,
    65536,
    JSON.stringify(completionsBody),
  );
  const lengthMessage = completionsRecords
    .filter((r) => r.type === 'message_end' && r.message.role === 'assistant')
    .at(-1).message;
  assert.equal(lengthMessage.stopReason, 'length', JSON.stringify(lengthMessage));
  assert.equal(lengthMessage.usage?.output, 16384, JSON.stringify(lengthMessage));
  assert.deepEqual(completionsRecords.at(-1), { type: 'agent_settled', aborted: false });

  const responses = f.spawn({ model: 'contract-responses/gemini-4-neon' });
  await turn(responses, 'hi');
  await responses.close();

  const responsesBody = requests.at(-1).body;
  assert.equal(responsesBody.max_output_tokens, 65536, JSON.stringify(responsesBody));
});

test('openai-completions forwards xhigh only when thinkingLevelMap opts it in (Copilot vs OpenRouter)', async (t) => {
  const f = await fixture(t);
  const requests = [];
  const sse = [
    'data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gemini-4-hydrogen","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}\n\n',
    'data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gemini-4-hydrogen","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}\n\n',
    'data: [DONE]\n\n',
  ].join('');
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      requests.push(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.end(sse);
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const { port } = server.address();

  const baseModel = {
    id: 'gemini-4-hydrogen',
    name: 'Gemini 4 Hydrogen',
    reasoning: true,
    input: ['text', 'image'],
    contextWindow: 1048576,
    maxTokens: 65536,
  };
  writeFileSync(
    join(f.dirs.agent, 'models.json'),
    JSON.stringify({
      providers: {
        'copilot-completions': {
          baseUrl: `http://127.0.0.1:${port}/v1`,
          api: 'openai-completions',
          apiKey: 'contract-key',
          models: [{ ...baseModel, thinkingLevelMap: { xhigh: 'xhigh' } }],
        },
        'openrouter-completions': {
          baseUrl: `http://127.0.0.1:${port}/v1`,
          api: 'openai-completions',
          apiKey: 'contract-key',
          models: [baseModel],
        },
      },
    }),
  );

  const copilot = f.spawn({ model: 'copilot-completions/gemini-4-hydrogen', args: ['--thinking', 'xhigh'] });
  await turn(copilot, 'hi');
  await copilot.close();
  assert.equal(requests.at(-1).reasoning_effort, 'xhigh', JSON.stringify(requests.at(-1)));

  const openrouter = f.spawn({ model: 'openrouter-completions/gemini-4-hydrogen', args: ['--thinking', 'xhigh'] });
  await turn(openrouter, 'hi');
  await openrouter.close();
  assert.equal(requests.at(-1).reasoning_effort, 'high', JSON.stringify(requests.at(-1)));
});
