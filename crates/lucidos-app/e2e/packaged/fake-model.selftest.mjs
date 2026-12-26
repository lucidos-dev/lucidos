import assert from 'node:assert/strict';
import { request as httpRequest } from 'node:http';
import { DEFAULT_REPLY, FAKE_MODEL_ID, startFakeModel } from './fake-model.mjs';

const TOOLS = [{ type: 'function', function: { name: 'save_note', parameters: { type: 'object' } } }];

async function post(baseUrl, body) {
  const response = await fetch(`${baseUrl}/chat/completions`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: 'Bearer unused' },
    body: JSON.stringify(body),
  });
  assert.equal(response.status, 200);
  return response;
}

async function streamed(baseUrl, body) {
  const text = await (await post(baseUrl, { ...body, stream: true, stream_options: { include_usage: true } })).text();
  const frames = text.split('\n\n').filter(Boolean).map(frame => frame.replace(/^data: /, ''));
  assert.equal(frames.at(-1), '[DONE]');
  const chunks = frames.slice(0, -1).map(frame => JSON.parse(frame));
  assert.ok(chunks.at(-1).usage, 'the last chunk carries usage');
  const deltas = chunks.flatMap(chunk => chunk.choices.map(choice => choice.delta));
  return {
    content: deltas.map(delta => delta.content ?? '').join(''),
    toolCalls: deltas.flatMap(delta => delta.tool_calls ?? []),
    finish: chunks.flatMap(chunk => chunk.choices).map(choice => choice.finish_reason).filter(Boolean),
  };
}

function rawStatus(port, host) {
  return new Promise((resolve, reject) => {
    const outgoing = httpRequest({ host: '127.0.0.1', port, path: '/v1/models', headers: { host } }, response => {
      response.resume();
      resolve(response.statusCode);
    });
    outgoing.on('error', reject);
    outgoing.end();
  });
}

const fake = await startFakeModel({
  script: [
    {
      label: 'save',
      when: { lastUser: 'save a note', toolOffered: 'save_note' },
      reply: { toolCalls: [{ name: 'save_note', arguments: { path: 'notes/plan.md', content: 'Plan' } }] },
    },
    { label: 'saved', when: { afterTool: 'save_note' }, reply: request => ({ text: `Saved: ${request.toolResult.content}` }) },
    { label: 'stale-result', when: { afterTool: 'save_note' }, reply: { text: 'A tool result counted twice.' } },
    { label: 'next-turn', when: { lastUser: 'share the plan' }, reply: { text: 'Shared.' } },
    { label: 'unoffered', when: { lastUser: 'call the missing tool' }, reply: { toolCalls: [{ name: 'missing_tool' }] } },
  ],
});
try {
  assert.match(fake.baseUrl, /^http:\/\/127\.0\.0\.1:\d+\/v1$/);
  const models = await (await fetch(`${fake.baseUrl}/models`)).json();
  assert.deepEqual(models.data.map(m => m.id), [FAKE_MODEL_ID]);

  const user = { role: 'user', content: 'Please save a note about the plan.' };
  const call = await streamed(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [user], tools: TOOLS });
  assert.equal(call.content, '');
  assert.deepEqual(call.finish, ['tool_calls']);
  assert.equal(call.toolCalls.length, 1);
  assert.equal(call.toolCalls[0].function.name, 'save_note');
  assert.deepEqual(JSON.parse(call.toolCalls[0].function.arguments), { path: 'notes/plan.md', content: 'Plan' });

  const assistant = { role: 'assistant', content: null, tool_calls: [{ id: call.toolCalls[0].id, type: 'function', function: call.toolCalls[0].function }] };
  const result = { role: 'tool', tool_call_id: call.toolCalls[0].id, content: 'notes/plan.md written' };
  const nudge = { role: 'user', content: 'Results above. The user never sees tool results.' };
  const followUp = await streamed(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [user, assistant, result, nudge], tools: TOOLS });
  assert.equal(followUp.content, 'Saved: notes/plan.md written', 'a user nudge after the tool result keeps the tool result');
  assert.deepEqual(followUp.finish, ['stop']);

  const nextTurn = { role: 'user', content: 'Now share the plan.' };
  const rebuilt = { ...assistant, tool_calls: [{ ...assistant.tool_calls[0], id: 'call_history_0' }] };
  const history = { ...result, tool_call_id: 'call_history_0' };
  const shared = await streamed(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [user, rebuilt, history, nextTurn], tools: TOOLS });
  assert.equal(shared.content, 'Shared.', 'an answered tool result is history in the next turn, even under a rebuilt call id');

  const answered = { role: 'assistant', content: 'Saved.' };
  const later = await streamed(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [user, assistant, result, answered, nudge], tools: TOOLS });
  assert.equal(later.content, DEFAULT_REPLY, 'a tool result before the last assistant message is history');

  const repeated = await streamed(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [user], tools: TOOLS });
  assert.equal(repeated.content, DEFAULT_REPLY, 'a consumed step does not fire twice');

  const aux = await (await post(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [{ role: 'user', content: 'Title this thread' }] })).json();
  assert.equal(aux.choices[0].message.content, DEFAULT_REPLY);
  assert.equal(aux.choices[0].finish_reason, 'stop');

  const unoffered = await streamed(fake.baseUrl, { model: FAKE_MODEL_ID, messages: [{ role: 'user', content: 'call the missing tool' }], tools: TOOLS });
  assert.equal(unoffered.toolCalls.length, 0);
  assert.match(unoffered.content, /missing_tool, which the engine did not offer/);
  assert.equal(fake.scriptErrors.length, 1);

  const port = new URL(fake.baseUrl).port;
  assert.equal(await rawStatus(port, `127.0.0.1:${port}`), 200);
  assert.equal(await rawStatus(port, 'example.com'), 421);

  assert.deepEqual(fake.requests.map(r => r.step), ['save', 'saved', 'next-turn', null, null, null, 'unoffered']);
  assert.deepEqual(fake.unusedSteps(), ['stale-result']);
} finally {
  await fake.close();
}
console.log('fake-model selftest passed');
