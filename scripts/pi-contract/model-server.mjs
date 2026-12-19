import http from 'node:http';

const USAGE = { promptTokenCount: 11, candidatesTokenCount: 7, totalTokenCount: 18 };

function chunk(step) {
  return {
    candidates: [
      {
        content: { role: 'model', parts: step.parts },
        finishReason: step.finishReason ?? 'STOP',
        index: 0,
      },
    ],
    usageMetadata: step.usage ?? USAGE,
    modelVersion: 'pi-contract',
    responseId: `resp-${Date.now()}`,
  };
}

export function text(value) {
  return { parts: [{ text: value }] };
}

export function toolCalls(...calls) {
  return { parts: calls.map(([name, args]) => ({ functionCall: { name, args } })) };
}

export function toolCall(name, args) {
  return toolCalls([name, args]);
}

export function held(step) {
  let release;
  const until = new Promise((resolve) => {
    release = resolve;
  });
  return { step: { ...step, until }, release };
}

export async function startModelServer() {
  const state = { steps: [], requests: [], connects: [], strays: [], exhausted: 0 };

  const server = http.createServer((req, res) => {
    if (!req.url.startsWith('/')) {
      state.connects.push(req.url);
      req.resume();
      res.writeHead(502).end();
      return;
    }
    const bodyChunks = [];
    req.on('data', (c) => bodyChunks.push(c));
    req.on('end', async () => {
      const raw = Buffer.concat(bodyChunks).toString('utf8');
      const streaming = req.url.includes(':streamGenerateContent');
      if (!streaming && !req.url.includes(':generateContent')) {
        state.strays.push({ method: req.method, url: req.url });
        res.writeHead(404).end();
        return;
      }
      let body = null;
      try {
        body = JSON.parse(raw);
      } catch {
        body = { unparsed: raw };
      }
      state.requests.push({ url: req.url, headers: req.headers, body });
      let step = state.steps.shift();
      if (!step) {
        state.exhausted += 1;
        step = text('pi-contract: script exhausted');
      }
      if (step.delayMs) await new Promise((r) => setTimeout(r, step.delayMs));
      if (step.until) await step.until;
      if (step.status) {
        res.writeHead(step.status, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ error: { code: step.status, message: step.message ?? 'scripted failure', status: 'UNAVAILABLE' } }));
        return;
      }
      if (!streaming) {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify(chunk(step)));
        return;
      }
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(`data: ${JSON.stringify(chunk(step))}\r\n\r\n`);
      res.end();
    });
  });

  server.on('connect', (req, socket) => {
    state.connects.push(req.url);
    socket.on('error', () => {});
    socket.end('HTTP/1.1 502 Bad Gateway\r\n\r\n');
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();

  return {
    port,
    baseUrl: `http://127.0.0.1:${port}/v1beta`,
    proxyUrl: `http://127.0.0.1:${port}`,
    state,
    script(...steps) {
      state.steps.push(...steps);
    },
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}
