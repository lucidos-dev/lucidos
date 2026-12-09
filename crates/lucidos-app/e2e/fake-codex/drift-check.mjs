#!/usr/bin/env node

import { spawn } from 'node:child_process';
import { mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const EXIT_IN_STEP = 0;
export const EXIT_DRIFT = 1;
export const EXIT_UNKNOWN = 2;

const FAKE = fileURLToPath(new URL('./codex.mjs', import.meta.url));
const MANAGED = join(homedir(), '.lucidos', 'codex', 'current', 'bin', 'codex');
const MODEL = 'gpt-6-luna';
const TURN_TIMEOUT_MS = 120_000;
const MISSING_ID = '00000000-0000-4000-8000-000000000099';

const KNOWN_IGNORED = new Set([
  'remoteControl/status/changed',
  'thread/settings/updated',
  'thread/status/changed',
]);

const RESPONSES = {
  1: 'initialize', 2: 'turn/steer', 3: 'thread/start', 4: 'mcpServerStatus/list', 5: 'turn/start',
};

const typeOf = (value) => value === null ? 'null' : Array.isArray(value) ? 'array' : typeof value;
const fields = (obj, keys) => keys.map((key) => `${key}:${typeOf(obj?.[key])}`).join(',');
const itemFields = new Map([
  ['agentMessage', ['text']],
  ['commandExecution', ['command', 'aggregatedOutput', 'exitCode', 'status']],
  ['fileChange', ['changes', 'status']],
  ['mcpToolCall', ['server', 'tool', 'arguments', 'result', 'error', 'status']],
  ['webSearch', ['query']],
]);

function errorShape(error) {
  const info = error?.codexErrorInfo ?? error?.codex_error_info;
  const detail = error?.additionalDetails ?? error?.additional_details;
  return `${fields(error, ['message'])},info:${typeOf(info)},detail:${typeOf(detail?.detailedExplanation ?? detail?.detailed_explanation)}`;
}

function responseShape(line) {
  const method = RESPONSES[line.id] ?? `unknown id ${line.id}`;
  if ('error' in line) {
    const message = line.error?.message;
    const refused = method === 'turn/steer' && typeof message === 'string'
      ? `:${message.toLowerCase().startsWith('thread not found') ? 'thread not found' : 'other refusal'}` : '';
    return `response/${method}/error{${fields(line.error, ['message'])}}${refused}`;
  }
  const result = line.result;
  switch (method) {
    case 'initialize':
      return `response/${method}{${fields(result, ['userAgent'])}}`;
    case 'thread/start':
      return `response/${method}{${fields(result, ['model'])},thread.${fields(result?.thread, ['id'])},provider:${typeOf(result?.modelProvider ?? result?.thread?.modelProvider)}}`;
    case 'turn/start':
      return `response/${method}{turn.${fields(result?.turn, ['id'])}}`;
    case 'mcpServerStatus/list':
      return `response/${method}{${fields(result, ['data', 'nextCursor'])}}`;
    default:
      return `response/${method}{result:${typeOf(result)}}`;
  }
}

export function signature(line) {
  if (!line || typeof line !== 'object') return null;
  const { method, params = {} } = line;
  if (typeof method !== 'string') return Number.isSafeInteger(line.id) ? responseShape(line) : null;
  const thread = fields(params, ['threadId']);
  switch (method) {
    case 'thread/started':
      return `${method}{${fields(params?.thread, ['id', 'parentThreadId'])}}`;
    case 'turn/started':
      return `${method}{${thread},turn.${fields(params?.turn, ['id'])}}`;
    case 'turn/completed':
      return `${method}/${params?.turn?.status}{${thread},${params?.turn?.status === 'failed' ? errorShape(params.turn.error) : ''}}`;
    case 'item/started':
    case 'item/completed': {
      const item = params?.item;
      const phase = item?.type === 'agentMessage' && method === 'item/completed' ? `/${item.phase}` : '';
      const keys = item?.type === 'agentMessage' && method === 'item/started' ? [] : (itemFields.get(item?.type) ?? []);
      return `${method}/${item?.type}${phase}{${thread},${fields(item, ['id', ...keys])}}`;
    }
    case 'item/agentMessage/delta':
      return `${method}{${thread},${fields(params, ['itemId', 'delta'])}}`;
    case 'item/reasoning/textDelta':
    case 'item/reasoning/summaryTextDelta':
      return `${method}{${thread},${fields(params, ['delta'])}}`;
    case 'thread/tokenUsage/updated':
      return `${method}{${thread},${fields(params, ['turnId'])},${fields(params?.tokenUsage?.last, ['inputTokens', 'cachedInputTokens', 'cacheWriteInputTokens', 'outputTokens'])}}`;
    case 'error':
      return `${method}{${thread},${errorShape(params?.error)}}`;
    case 'turn/plan/updated': {
      const steps = params?.plan;
      const plan = Array.isArray(steps)
        ? steps.map((step) => `${fields(step, ['step'])},completed:${step?.status === 'completed'}`).join('|')
        : typeOf(steps);
      return `${method}{${thread},plan:[${plan}]}`;
    }
    default:
      return null;
  }
}

export function shapeOf(lines) {
  const responses = [];
  const notifications = [];
  let previousDelta;
  for (const line of lines) {
    const sig = signature(line);
    if (sig === null) continue;
    if (typeof line.method !== 'string') {
      responses.push(sig);
      continue;
    }
    const delta = /delta$/i.test(line.method ?? '') && typeof line.params?.delta === 'string'
      ? `${sig}:${line.params.threadId}:${line.params.turnId}:${line.params.itemId}`
      : undefined;
    if (delta === undefined || delta !== previousDelta) notifications.push(sig);
    previousDelta = delta;
  }
  return [...responses, ...notifications];
}

function completedMessages(lines) {
  return lines.filter((line) => line?.method === 'item/completed' && line.params?.item?.type === 'agentMessage')
    .map((line) => line.params.item);
}

function matchOptionalCommentary(real, fake) {
  const realMessages = completedMessages(real);
  if (realMessages.length !== 1 || realMessages[0].phase !== 'final_answer') return fake;
  const commentaryIds = new Set(completedMessages(fake)
    .filter((item) => item.phase === 'commentary').map((item) => item.id));
  return fake.filter((line) => {
    if (line?.method === 'item/started' || line?.method === 'item/completed') {
      return !commentaryIds.has(line.params?.item?.id);
    }
    if (line?.method === 'item/agentMessage/delta') return !commentaryIds.has(line.params?.itemId);
    return true;
  });
}

export function unknownKinds(lines) {
  return [...new Set(lines.filter((line) => signature(line) === null)
    .map((line) => line?.method ?? '(unrecognized frame)')
    .filter((kind) => !KNOWN_IGNORED.has(kind)))];
}

export function diffShapes(real, fake) {
  const diffs = [];
  for (let i = 0; i < Math.max(real.length, fake.length); i++) {
    if (real[i] !== fake[i]) diffs.push(`#${i}: real ${real[i] ?? '(none)'} | fake ${fake[i] ?? '(none)'}`);
  }
  return diffs;
}

async function replay(binary, args, cwd, prompt) {
  const child = spawn(binary, [...args, 'app-server'], { cwd, stdio: ['pipe', 'pipe', 'ignore'] });
  const stdout = createInterface({ input: child.stdout, crlfDelay: Infinity });
  const lines = [];
  let failure = 'stdout closed';
  child.on('error', (error) => { failure = error.code ?? error.message; stdout.close(); });
  child.stdin.on('error', (error) => { failure = error.code ?? error.message; stdout.close(); });
  let waitingFor = 'initialize';
  const timer = setTimeout(() => {
    failure = `no reply within ${TURN_TIMEOUT_MS / 1000}s`;
    child.kill('SIGKILL');
    stdout.close();
  }, TURN_TIMEOUT_MS);
  const reader = stdout[Symbol.asyncIterator]();
  const send = (method, params, id) => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  const until = async (label, matches) => {
    waitingFor = label;
    while (true) {
      const { value, done } = await reader.next();
      if (done) throw new Error(failure);
      let line;
      try {
        line = JSON.parse(value);
      } catch {
        line = null;
      }
      lines.push(line);
      if (matches(line)) return line;
    }
  };
  const request = (id, params) => {
    send(RESPONSES[id], params, id);
    return until(RESPONSES[id], (line) => line?.id === id);
  };
  try {
    const init = await request(1, {
      clientInfo: { name: 'lucidos-drift-check', version: '1.0.0' },
      capabilities: { experimentalApi: true },
    });
    if (init.error) throw new Error('request rejected');
    send('initialized');
    await request(2, { threadId: MISSING_ID, expectedTurnId: MISSING_ID, input: [] });
    if (prompt === undefined) return lines;

    const thread = await request(3, {
      cwd, model: MODEL, ephemeral: true, sandbox: 'read-only', approvalPolicy: 'never',
      config: { project_doc_max_bytes: 0 },
    });
    const threadId = thread.result?.thread?.id;
    if (!threadId) throw new Error('missing thread id');
    await request(4, { threadId, detail: 'toolsAndAuthOnly' });
    const turn = await request(5, { threadId, effort: 'low', input: [{ type: 'text', text: prompt }] });
    if (turn.error) throw new Error('request rejected');
    const isEnd = (line) => line?.method === 'turn/completed';
    const end = lines.find(isEnd) ?? await until('turn/completed', isEnd);
    if (end.params?.turn?.status === 'failed') throw new Error('provider turn failed');
    return lines;
  } catch (error) {
    throw new Error(`${waitingFor}: ${error.message}`);
  } finally {
    clearTimeout(timer);
    await reader.return();
    child.stdin.destroy();
    child.kill();
  }
}

const SCENARIOS = {
  probe: undefined,
  first: 'Say Ready in commentary, then reply OK.',
};

async function runAll(binary, args, cwd) {
  const runs = {};
  for (const [name, prompt] of Object.entries(SCENARIOS)) {
    try {
      runs[name] = await replay(binary, args, cwd, prompt);
    } catch (error) {
      throw new Error(`${name}: ${error.message}`);
    }
  }
  return runs;
}

async function main(args) {
  if (args.length !== 0 && (args.length !== 2 || args[0] !== '--real' || !args[1])) {
    console.log('UNKNOWN: usage: drift-check.mjs [--real <codex>]');
    return EXIT_UNKNOWN;
  }
  const real = args[1] ?? MANAGED;
  let resolved;
  try {
    resolved = realpathSync(real);
  } catch {
    console.log(`UNKNOWN: no real codex at ${real}`);
    return EXIT_UNKNOWN;
  }
  if (resolved === realpathSync(FAKE)) {
    console.log(`UNKNOWN: ${real} is the fake itself`);
    return EXIT_UNKNOWN;
  }
  const cwd = mkdtempSync(join(tmpdir(), 'codex-drift-'));
  try {
    let realRuns;
    try {
      realRuns = await runAll(resolved, [], cwd);
    } catch (error) {
      console.log(`UNKNOWN: the real codex did not complete ${error.message}`);
      return EXIT_UNKNOWN;
    }
    let fakeRuns;
    try {
      fakeRuns = await runAll(process.execPath, [FAKE], cwd);
    } catch (error) {
      console.log(`DRIFT fake: the fake did not complete the script: ${error.message}`);
      return EXIT_DRIFT;
    }
    console.log(`real: ${resolved}`);
    let drift = false;
    for (const name of Object.keys(SCENARIOS)) {
      const diffs = diffShapes(shapeOf(realRuns[name]), shapeOf(matchOptionalCommentary(realRuns[name], fakeRuns[name])));
      for (const d of diffs) console.log(`DRIFT ${name} ${d}`);
      drift ||= diffs.length > 0;
      for (const kind of unknownKinds(realRuns[name])) console.log(`NOTICE ${name}: real sends ${kind}, which the engine ignores`);
    }
    console.log(drift ? 'DRIFT: the fake no longer matches the real Codex' : 'IN STEP');
    return drift ? EXIT_DRIFT : EXIT_IN_STEP;
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
}

const invokedAs = process.argv[1] && pathToFileURL(realpathSync(process.argv[1])).href;
if (import.meta.url === invokedAs) {
  main(process.argv.slice(2)).then(
    (code) => { process.exitCode = code; },
    (error) => {
      console.log(`UNKNOWN: the drift check failed: ${error.message}`);
      process.exitCode = EXIT_UNKNOWN;
    },
  );
}
