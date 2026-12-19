#!/usr/bin/env node

import { createInterface } from 'node:readline';

const threadId = '00000000-0000-4000-8000-000000000001';
const defaultModel = 'gpt-6-luna';
let thread;
let turnCount = 0;

function send(frame) {
  process.stdout.write(JSON.stringify(frame) + '\n');
}

function notify(method, params) {
  send({ method, params });
}

function handle({ id, method, params = {} }) {
  if (id === undefined) return;
  const reply = (result) => send({ id, result });
  const reject = (message, code = -32600) => send({ id, error: { code, message } });

  switch (method) {
    case 'initialize':
      reply({ userAgent: 'fake-codex' });
      break;
    case 'thread/start': {
      const model = params.model ?? defaultModel;
      thread = { id: threadId, turns: [], parentThreadId: null };
      reply({ thread, model, modelProvider: 'openai' });
      notify('thread/started', { thread });
      break;
    }
    case 'mcpServerStatus/list':
      reply({ data: [], nextCursor: null });
      break;
    case 'turn/steer':
      reject(params.threadId === thread?.id ? 'no active turn' : `thread not found: ${params.threadId}`);
      break;
    case 'turn/start': {
      if (!thread || params.threadId !== thread.id) {
        reject(`thread not found: ${params.threadId}`);
        break;
      }
      const turnId = `turn-${++turnCount}`;
      const context = { threadId, turnId };
      const turn = { id: turnId, status: 'inProgress', error: null };
      const item = (event, value) => notify(`item/${event}`, { ...context, item: value });
      const message = (phase, text) => {
        const id = `${turnId}-${phase}`;
        item('started', { id, type: 'agentMessage', text: '', phase });
        notify('item/agentMessage/delta', { ...context, itemId: id, delta: text });
        item('completed', { id, type: 'agentMessage', text, phase });
      };
      reply({ turn });
      notify('turn/started', { threadId, turn });
      const user = { id: `${turnId}-user`, type: 'userMessage', content: params.input };
      item('started', user);
      item('completed', user);
      const text = (params.input ?? []).filter((input) => input.type === 'text').map((input) => input.text).join('\n');
      if (text === 'Simulate a failed turn.') {
        const error = { message: 'Fake Codex turn failed.' };
        notify('error', { ...context, error, willRetry: false });
        notify('turn/completed', { threadId, turn: { ...turn, status: 'failed', error } });
        break;
      }
      if (/\bcommentary\b/i.test(text)) message('commentary', 'Ready');
      message('final_answer', text.match(/Say exactly: "([^"]+)"/i)?.[1] ?? 'OK');
      notify('thread/tokenUsage/updated', {
        ...context,
        tokenUsage: { last: { inputTokens: 10, cachedInputTokens: 0, cacheWriteInputTokens: 0, outputTokens: 2 } },
      });
      notify('turn/completed', { threadId, turn: { ...turn, status: 'completed' } });
      break;
    }
    default:
      reject(`unknown method: ${method}`, -32601);
  }
}

if (process.argv[2] === '--version') {
  console.log('codex-cli 0.174.0');
} else if (process.argv[2] === 'app-server') {
  const stdin = createInterface({ input: process.stdin, crlfDelay: Infinity });
  for await (const line of stdin) {
    let frame;
    try {
      frame = JSON.parse(line);
    } catch {
      send({ id: null, error: { code: -32700, message: 'Parse error' } });
      continue;
    }
    if (frame && typeof frame === 'object') handle(frame);
  }
} else {
  console.error('Usage: codex.mjs app-server | --version');
  process.exitCode = 1;
}
