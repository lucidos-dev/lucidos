import { createServer } from 'node:http';

export const FAKE_MODEL_ID = 'fake-local-model';
export const DEFAULT_REPLY = 'Simulated reply from the fake model.';

const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '[::1]']);

function messageText(message) {
  if (typeof message?.content === 'string') return message.content;
  if (Array.isArray(message?.content)) {
    return message.content.map(part => (typeof part === 'string' ? part : part?.text ?? '')).join('');
  }
  return '';
}

export function describeRequest(body) {
  const messages = Array.isArray(body.messages) ? body.messages : [];
  const lastUser = [...messages].reverse().find(m => m.role === 'user');
  const lastAssistantIndex = messages.findLastIndex(m => m.role === 'assistant');
  const lastAssistant = messages[lastAssistantIndex];
  const toolMessage = messages.slice(lastAssistantIndex + 1).findLast(m => m.role === 'tool');
  const toolNames = (body.tools ?? []).map(t => t.function?.name ?? t.name).filter(Boolean);
  const answeredCall = (lastAssistant?.tool_calls ?? []).find(c => c.id === toolMessage?.tool_call_id);
  return {
    model: body.model,
    stream: body.stream === true,
    toolNames,
    lastUser: messageText(lastUser),
    tail: messages.slice(-6).map(m => ({
      role: m.role,
      text: messageText(m).slice(0, 120),
      calls: (m.tool_calls ?? []).map(c => c.function?.name),
    })),
    toolResult: toolMessage ? { name: answeredCall?.function?.name, content: messageText(toolMessage) } : undefined,
  };
}

function matches(step, request) {
  const when = step.when ?? {};
  if (when.lastUser !== undefined && !new RegExp(when.lastUser, 'i').test(request.lastUser)) return false;
  if (when.toolOffered !== undefined && !request.toolNames.includes(when.toolOffered)) return false;
  if (when.afterTool !== undefined && request.toolResult?.name !== when.afterTool) return false;
  if (when.afterTool === undefined && request.toolResult !== undefined) return false;
  if (when.tools === false && request.toolNames.length > 0) return false;
  return true;
}

function resolveReply(step, request, scriptErrors) {
  const reply = typeof step.reply === 'function' ? step.reply(request) : step.reply;
  const missing = (reply.toolCalls ?? []).map(c => c.name).filter(name => !request.toolNames.includes(name));
  if (missing.length === 0) return reply;
  const error = `step ${step.label ?? '?'} calls ${missing.join(', ')}, which the engine did not offer`;
  scriptErrors.push(error);
  return { text: `Fake model script error: ${error}.` };
}

function completionId(counter) {
  return `chatcmpl-fake-${counter}`;
}

function toolCallsOf(reply, counter) {
  return (reply.toolCalls ?? []).map((call, index) => ({
    id: `call_fake_${counter}_${index}`,
    type: 'function',
    function: { name: call.name, arguments: JSON.stringify(call.arguments ?? {}) },
  }));
}

const USAGE = { prompt_tokens: 12, completion_tokens: 8, total_tokens: 20 };

function completionBody(reply, model, counter) {
  const toolCalls = toolCallsOf(reply, counter);
  const message = { role: 'assistant', content: toolCalls.length ? null : reply.text ?? '' };
  if (toolCalls.length) message.tool_calls = toolCalls;
  return {
    id: completionId(counter),
    object: 'chat.completion',
    created: Math.floor(Date.now() / 1000),
    model,
    choices: [{ index: 0, message, finish_reason: toolCalls.length ? 'tool_calls' : 'stop' }],
    usage: USAGE,
  };
}

function streamChunks(reply, model, counter) {
  const base = { id: completionId(counter), object: 'chat.completion.chunk', created: Math.floor(Date.now() / 1000), model };
  const chunk = (delta, finish = null) => ({ ...base, choices: [{ index: 0, delta, finish_reason: finish }] });
  const toolCalls = toolCallsOf(reply, counter);
  const chunks = [chunk({ role: 'assistant', content: '' })];
  if (toolCalls.length) {
    toolCalls.forEach((call, index) => chunks.push(chunk({ tool_calls: [{ index, ...call }] })));
    chunks.push(chunk({}, 'tool_calls'));
  } else {
    for (const word of (reply.text ?? '').split(/(?<= )/)) chunks.push(chunk({ content: word }));
    chunks.push(chunk({}, 'stop'));
  }
  chunks.push({ ...base, choices: [], usage: USAGE });
  return chunks;
}

function readBody(request) {
  return new Promise((resolve, reject) => {
    const parts = [];
    request.on('data', part => parts.push(part));
    request.on('end', () => resolve(Buffer.concat(parts).toString('utf8')));
    request.on('error', reject);
  });
}

function json(response, status, body) {
  response.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));
}

export async function startFakeModel({ script = [], fallback = DEFAULT_REPLY } = {}) {
  const steps = script.map(step => ({ ...step, used: false }));
  const requests = [];
  const scriptErrors = [];
  const answeredResults = new Set();
  let counter = 0;

  const server = createServer(async (request, response) => {
    const host = (request.headers.host ?? '').replace(/:\d+$/, '');
    if (!LOOPBACK_HOSTS.has(host)) return json(response, 421, { error: { message: `not a loopback host: ${host}` } });
    const path = new URL(request.url, 'http://fake-model').pathname.replace(/\/+$/, '');
    if (request.method === 'GET' && path === '/v1/models') {
      return json(response, 200, { object: 'list', data: [{ id: FAKE_MODEL_ID, object: 'model', owned_by: 'fake' }] });
    }
    if (request.method !== 'POST' || path !== '/v1/chat/completions') {
      return json(response, 404, { error: { message: `fake model has no ${request.method} ${path}` } });
    }
    let body;
    try {
      body = JSON.parse(await readBody(request));
    } catch (error) {
      return json(response, 400, { error: { message: `request body is not JSON: ${error.message}` } });
    }
    counter += 1;
    const described = describeRequest(body);
    const resultKey = described.toolResult && `${described.toolResult.name}\n${described.toolResult.content}`;
    if (resultKey && answeredResults.has(resultKey)) delete described.toolResult;
    else if (resultKey && described.toolNames.length > 0) answeredResults.add(resultKey);
    const step = steps.find(s => (s.repeat || !s.used) && matches(s, described));
    if (step) step.used = true;
    const reply = step ? resolveReply(step, described, scriptErrors) : { text: fallback };
    requests.push({ ...described, at: new Date().toISOString(), step: step?.label ?? null, reply });
    const model = body.model ?? FAKE_MODEL_ID;
    if (!described.stream) return json(response, 200, completionBody(reply, model, counter));
    response.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
    for (const chunk of streamChunks(reply, model, counter)) response.write(`data: ${JSON.stringify(chunk)}\n\n`);
    response.end('data: [DONE]\n\n');
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const { port } = server.address();
  return {
    baseUrl: `http://127.0.0.1:${port}/v1`,
    requests,
    scriptErrors,
    unusedSteps: () => steps.filter(s => !s.used && !s.repeat).map(s => s.label ?? '?'),
    close: () => new Promise(resolve => server.close(resolve)),
  };
}
