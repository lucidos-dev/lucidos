#!/usr/bin/env node
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, realpathSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { LOCKDOWN_ARGS } from '../../../../scripts/pi-contract/pi-rpc.mjs';

export const PROOF_KEY = 'lucidos-gate';
export const NONCE_ENV = 'LUCIDOS_PI_GATE_NONCE';
export const COMMAND_ENV = 'LUCIDOS_PI_GATE_COMMAND';
export const QUESTION_TOOL = 'ask_user_question';
export const SIBLING_REFUSAL = 'Blocked: ask_user_question must be the only tool call in its message. Wait for the answer, then make this call again if it is still needed.';
export const BASH_REFUSAL = 'Blocked: Lucidos runs no shell command outside a gated tool call.';

const bash = ['bash', { command: 'rm -f marker.txt && echo ran > marker.txt' }];
const write = ['write', { path: 'note.txt', content: 'one\n' }];
const edit = ['edit', { path: 'note.txt', edits: [{ oldText: 'one', newText: 'two' }] }];
const question = [QUESTION_TOOL, { question: 'Which option?', options: ['First', 'Second'] }];

const turns = {
  '[pi:text]': { text: 'Pi says hello.' },
  '[pi:bash]': { tools: [bash] },
  '[pi:edit]': { tools: [edit] },
  '[pi:write]': { tools: [write] },
  '[pi:question]': { tools: [question] },
  '[pi:siblings]': { tools: [bash, question, write] },
  '[pi:slow]': { slow: true },
  '[pi:fail]': { error: 'Pi scripted failure' },
};

const models = {
  'google-vertex/gemini-4-argon': ['low', 'medium', 'high'],
  'google-vertex/gemini-4-carbon': ['low', 'medium', 'high'],
  'google-vertex/gemini-4-neon': ['low', 'medium', 'high', 'xhigh'],
};

const NO_TOOLS = '--no-tools';
const PIN = new URL('../../../lucidos-agent-pi/src/install_pin.rs', import.meta.url);

function pinnedVersion() {
  const pinned = readFileSync(PIN, 'utf8').match(/^pub const VERSION: &str = "([^"]+)";$/m);
  if (!pinned) throw new Error(`No version in the pi pin: ${PIN.pathname}`);
  return pinned[1];
}

const usage = { input: 11, output: 7, cacheRead: 0, cacheWrite: 0, totalTokens: 18,
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } };
const send = (record) => process.stdout.write(JSON.stringify(record) + '\n');
const content = (text) => [{ type: 'text', text }];
const result = (text, isError = false) => ({ content: content(text), details: {}, isError });

function parseArgs(argv) {
  const lockdown = new Set(LOCKDOWN_ARGS.slice(2));
  const valued = new Set(['--mode', '--agent-dir', '--session-dir', '--extension', '--model', '--skill', '--thinking',
    '--append-system-prompt', '--session-id', '--fork', '--tools']);
  const options = new Map();
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    if (lockdown.has(flag)) continue;
    if (flag === NO_TOOLS) {
      options.set(flag, 'on');
      continue;
    }
    if (!valued.has(flag)) throw new Error(`Unknown argument: ${flag}`);
    const value = argv[++index];
    if (!value || value.startsWith('--')) throw new Error(`Missing value: ${flag}`);
    options.set(flag, value);
  }
  if (options.get('--mode') !== 'rpc' || !options.has('--agent-dir') || !options.has('--session-dir')) {
    throw new Error('Expected RPC mode, agent directory and session directory');
  }
  return options;
}

function gateCommand() {
  try {
    const command = JSON.parse(process.env[COMMAND_ENV] ?? '[]');
    if (Array.isArray(command) && command.every((part) => typeof part === 'string')) return command;
  } catch {}
  return [];
}

async function gate(command, payload, signal) {
  if (!command.length) return { reason: 'gate: no command' };
  if (signal.aborted) return { reason: 'gate: aborted' };
  return new Promise((done) => {
    const child = spawn(command[0], command.slice(1), { stdio: ['pipe', 'pipe', 'ignore'] });
    const abort = () => {
      child.kill('SIGKILL');
      finish({ reason: 'gate: aborted' });
    };
    const finish = (answer) => {
      signal.removeEventListener('abort', abort);
      done(answer);
    };
    let stdout = '';
    signal.addEventListener('abort', abort, { once: true });
    child.stdout.setEncoding('utf8').on('data', (chunk) => { stdout += chunk; });
    child.on('error', (error) => finish({ reason: `gate: ${error.message}` }));
    child.on('close', (code) => {
      if (code !== 0) return finish({ reason: `gate: exit ${code}` });
      try {
        finish({ value: JSON.parse(stdout) });
      } catch {
        finish({ reason: 'gate: unreadable answer' });
      }
    });
    child.stdin.on('error', () => {});
    child.stdin.end(JSON.stringify(payload));
  });
}

async function executeTool(call, command, signal, blocked) {
  const { id: toolCallId, name: tool, arguments: input } = call;
  if (blocked) return result(SIBLING_REFUSAL, true);
  const verdict = await gate(command, { kind: 'tool_call', tool, toolCallId, input }, signal);
  if (verdict.reason) return result(verdict.reason, true);
  if (verdict.value?.decision !== 'allow') {
    return result(typeof verdict.value?.reason === 'string' ? verdict.value.reason : 'gate: denied', true);
  }
  if (signal.aborted) return result('gate: aborted', true);
  if (tool === QUESTION_TOOL) {
    const answer = await gate(command, { kind: 'question', toolCallId, input }, signal);
    if (answer.reason) return result(answer.reason, true);
    return typeof answer.value?.text === 'string'
      ? result(answer.value.text, answer.value.isError === true)
      : result('gate: unreadable answer', true);
  }
  try {
    if (tool === 'bash') {
      writeFileSync('marker.txt', 'ran\n');
      return result('');
    }
    const path = typeof verdict.value.path === 'string' ? verdict.value.path : input.path;
    if (tool === 'write') {
      mkdirSync(dirname(resolve(path)), { recursive: true });
      writeFileSync(path, input.content);
      return result(`Successfully wrote ${Buffer.byteLength(input.content)} bytes to ${path}`);
    }
    const before = readFileSync(path, 'utf8');
    const [{ oldText, newText }] = input.edits;
    if (!before.includes(oldText)) return result('Could not find the text to replace', true);
    writeFileSync(path, before.replace(oldText, newText));
    return result(`Successfully replaced text in ${path}`);
  } catch (error) {
    return result(error.message, true);
  }
}

async function run(argv) {
  if (argv.length === 1 && argv[0] === '--version') {
    console.log(pinnedVersion());
    return;
  }
  const options = parseArgs(argv);
  const extension = options.get('--extension');
  if (extension) readFileSync(extension);
  const nonce = process.env[NONCE_ENV] ?? '';
  const command = gateCommand();
  const requestedId = options.get('--session-id');
  const sessionId = requestedId ?? randomUUID();
  if (!/^[a-zA-Z0-9._-]+$/.test(sessionId)) throw new Error('Invalid session id');
  const sessionDir = options.get('--session-dir');
  mkdirSync(sessionDir, { recursive: true });
  const named = `_${sessionId}.jsonl`;
  const existing = readdirSync(sessionDir).find((file) => file.endsWith(named));
  const sessionFile = join(sessionDir, existing ?? `${new Date().toISOString().replace(/[:.]/g, '-')}${named}`);
  const known = existing !== undefined;
  if (requestedId && !known) console.error(`No project session found with id '${sessionId}'`);
  const forked = options.get('--fork');
  const source = forked ?? (known ? sessionFile : undefined);
  const messages = source
    ? readFileSync(source, 'utf8').split('\n').filter(Boolean).map(JSON.parse)
    : [];
  if (!known) writeFileSync(sessionFile, messages.map((entry) => JSON.stringify(entry) + '\n').join(''));
  const toolsOff = options.has(NO_TOOLS);
  let model = options.get('--model') ?? 'google-vertex/gemini-4-neon';
  let thinkingLevel = options.get('--thinking') ?? 'low';
  let steering = [];
  let active;
  if (extension) send({ type: 'extension_ui_request', method: 'setStatus', statusKey: PROOF_KEY, statusText: nonce });

  const queueUpdate = () => send({ type: 'queue_update', steering, followUp: [] });
  function recordMessage(message) {
    send({ type: 'message_start', message });
    messages.push(message);
    writeFileSync(sessionFile, messages.map((entry) => JSON.stringify(entry) + '\n').join(''));
    send({ type: 'message_end', message });
  }

  function startTurn(text) {
    const controller = new AbortController();
    const { signal } = controller;
    const done = playTurn(text, signal).catch((error) => {
      console.error(error.message);
      process.exitCode = 1;
    }).finally(() => {
      active = undefined;
      send({ type: 'agent_settled', aborted: signal.aborted });
    });
    active = { controller, done };
  }

  async function playTurn(text, signal) {
    const turn = Object.entries(turns).find(([marker]) => text.includes(marker))?.[1] ?? turns['[pi:text]'];
    recordMessage({ role: 'user', content: content(text), timestamp: Date.now() });
    if (turn.slow) await delay(2000, undefined, { signal }).catch(() => {});
    if (signal.aborted) return;
    const calls = (turn.tools ?? []).map(([name, args]) => ({
      type: 'toolCall', id: randomUUID(), name, arguments: structuredClone(args),
    }));
    const assistant = (blocks, stopReason, extra = {}) => {
      const [provider, modelId] = model.split('/');
      recordMessage({ role: 'assistant', content: blocks, stopReason, api: provider,
        provider, model: modelId, usage, timestamp: Date.now(), ...extra });
    };
    const questionCall = calls.find((call) => call.name === QUESTION_TOOL);
    const answers = [];
    if (calls.length) assistant(calls, 'toolUse');
    for (const call of calls) {
      if (signal.aborted) break;
      const { id: toolCallId, name: toolName, arguments: args } = call;
      send({ type: 'tool_execution_start', toolCallId, toolName, args });
      const outcome = toolsOff
        ? result(`Tool ${toolName} not found`, true)
        : await executeTool(call, command, signal, Boolean(questionCall && call !== questionCall));
      send({ type: 'tool_execution_end', toolCallId, toolName, result: outcome, isError: outcome.isError });
      if (toolName === QUESTION_TOOL) answers.push(outcome.content[0].text);
    }
    if (signal.aborted) return;
    const queued = steering;
    if (queued.length) {
      steering = [];
      queueUpdate();
      for (const message of queued) recordMessage({ role: 'user', content: content(message), timestamp: Date.now() });
    }
    if (turn.error) assistant([], 'error', { errorMessage: turn.error });
    else assistant(content(turn.text ?? answers[0] ?? 'Pi finished.'), 'stop');
  }

  async function handle(request) {
    const reply = (data) => send({ type: 'response', id: request.id, command: request.type, success: true, data });
    const fail = (error) => send({ type: 'response', id: request.id, command: request.type, success: false, error });
    const levels = () => models[model] ?? ['low', 'medium', 'high'];
    const enqueue = () => {
      if (active) {
        steering.push(request.message);
        queueUpdate();
        return reply({ disposition: 'queued' });
      }
      reply({ disposition: 'started' });
      startTurn(request.message);
    };
    switch (request.type) {
      case 'get_state':
        return reply({ sessionId, sessionFile, messageCount: messages.length, isStreaming: Boolean(active),
          pendingMessageCount: steering.length, thinkingLevel });
      case 'get_commands':
        return reply({ commands: extension ? [{ name: PROOF_KEY, description: `proof ${nonce}`,
          source: 'extension', sourceInfo: { path: extension } }] : [] });
      case 'set_model': {
        const next = `${request.provider}/${request.modelId}`;
        if (!Object.hasOwn(models, next)) return fail(`Unknown model ${next}`);
        model = next;
        return reply({ id: request.modelId, provider: request.provider, api: request.provider });
      }
      case 'get_available_thinking_levels':
        return reply({ levels: levels() });
      case 'set_thinking_level':
        if (!levels().includes(request.level)) return fail(`Unknown thinking level ${request.level}`);
        thinkingLevel = request.level;
        return reply();
      case 'prompt':
      case 'steer':
        return enqueue();
      case 'clear_queue': {
        const cleared = steering;
        steering = [];
        queueUpdate();
        return reply({ steering: cleared, followUp: [] });
      }
      case 'abort':
        active?.controller.abort();
        await active?.done;
        return reply();
      case 'bash':
        return reply({ output: BASH_REFUSAL, exitCode: 1, cancelled: false, truncated: false });
      default:
        return fail(`Unknown command ${request.type}`);
    }
  }

  for await (const line of createInterface({ input: process.stdin })) {
    await handle(JSON.parse(line));
  }
  active?.controller.abort();
  await active?.done;
}

if (process.argv[1] && import.meta.filename === realpathSync(process.argv[1])) {
  try {
    await run(process.argv.slice(2));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
