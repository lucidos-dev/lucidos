import { execFile, spawn } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const ALLOWED_ORIGINS = new Map([
  [
    'claude-code',
    {
      host: 'storage.googleapis.com',
      pathPrefix: '/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases/',
    },
  ],
  [
    'codex',
    {
      host: 'github.com',
      pathPrefix: '/openai/codex/releases/download/',
    },
  ],
  [
    'pi',
    {
      host: 'github.com',
      pathPrefix: '/earendil-works/pi/releases/download/',
      archive: 'pi-darwin-arm64.tar.gz',
    },
  ],
  [
    'copilot',
    {
      host: 'github.com',
      pathPrefix: '/github/copilot-cli/releases/download/',
      archive: 'copilot-darwin-arm64.tar.gz',
    },
  ],
]);

const VERSION_RE = /^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const SHA256_RE = /^[0-9a-f]{64}$/;

export function validateSmokeInputs({ agent, version, artifactUrl, sha256 }) {
  const rule = ALLOWED_ORIGINS.get(agent);
  if (!rule) {
    throw new Error(`unsupported agent: ${agent}`);
  }
  if (typeof version !== 'string' || !VERSION_RE.test(version)) {
    throw new Error(`invalid version: ${version}`);
  }
  const normalizedSha = typeof sha256 === 'string' ? sha256.trim().toLowerCase() : '';
  if (!SHA256_RE.test(normalizedSha)) {
    throw new Error('sha256 must be 64 hexadecimal characters');
  }
  let parsed;
  try {
    parsed = new URL(artifactUrl);
  } catch {
    throw new Error('artifact_url is not a valid URL');
  }
  if (parsed.protocol !== 'https:') {
    throw new Error(`artifact_url must use https: ${parsed.protocol}`);
  }
  if (parsed.username || parsed.password || parsed.port || parsed.search || parsed.hash) {
    throw new Error('artifact_url must not contain credentials, port, query, or fragment');
  }
  if (parsed.hostname !== rule.host) {
    throw new Error(`artifact_url host ${parsed.hostname} is not allowed for ${agent}`);
  }
  const decodedPath = decodeURIComponent(parsed.pathname);
  if (decodedPath.split('/').includes('..') || !parsed.pathname.startsWith(rule.pathPrefix)) {
    throw new Error(`artifact_url path is outside the official ${agent} release prefix`);
  }
  if (rule.archive && decodedPath !== `${rule.pathPrefix}v${version}/${rule.archive}`) {
    throw new Error(`artifact_url does not name the ${agent} macOS arm64 archive for ${version}`);
  }
  return { agent, version, artifactUrl: parsed.href, sha256: normalizedSha };
}

export async function runCodexInitializeHandshake(command, args = ['app-server'], timeoutMs = 30_000) {
  const child = spawn(command, args, {
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  let stderr = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (chunk) => {
    stderr += chunk;
  });

  const stdout = createInterface({ input: child.stdout, crlfDelay: Infinity });
  const timer = setTimeout(() => {
    child.kill('SIGKILL');
    stdout.close();
  }, timeoutMs);

  try {
    child.stdin.write(
      JSON.stringify({
        jsonrpc: '2.0',
        id: 1,
        method: 'initialize',
        params: {
          clientInfo: { name: 'lucidos-release-smoke', version: '1.0.0' },
          capabilities: { experimentalApi: true },
        },
      }) + '\n',
    );
    for await (const raw of stdout) {
      let line;
      try {
        line = JSON.parse(raw);
      } catch {
        continue;
      }
      if (line?.id === 1) {
        if (line.error) {
          throw new Error(`codex initialize error: ${line.error.message ?? JSON.stringify(line.error)}`);
        }
        if (!line.result || typeof line.result !== 'object') {
          throw new Error('codex initialize returned no result object');
        }
        return line.result;
      }
    }
    throw new Error(`codex app-server exited before answering initialize${stderr ? `: ${stderr.trim()}` : ''}`);
  } finally {
    clearTimeout(timer);
    stdout.close();
    child.stdin.end();
    child.kill('SIGTERM');
  }
}

const COPILOT_SERVER_ARGS = ['--server', '--stdio', '--no-auto-update', '--no-auto-login'];
const COPILOT_PROTOCOL_VERSION = 4;
const COPILOT_TIMEOUT_MS = 30_000;
const MAX_FRAME_BYTES = 64 * 1024;

async function readCopilotPing(stdout, expectedMessage) {
  let buffer = Buffer.alloc(0);
  for await (const chunk of stdout) {
    buffer = Buffer.concat([buffer, chunk]);
    while (buffer.length) {
      if (buffer.length > MAX_FRAME_BYTES) {
        throw new Error('Copilot ping response exceeds the smoke check limit');
      }
      const headerEnd = buffer.indexOf('\r\n\r\n');
      if (headerEnd < 0) break;
      const headers = buffer.subarray(0, headerEnd).toString('ascii');
      const contentLength = /^Content-Length: (\d+)$/im.exec(headers);
      const frameEnd = headerEnd + 4 + Number(contentLength?.[1]);
      if (!Number.isSafeInteger(frameEnd) || frameEnd > MAX_FRAME_BYTES) {
        throw new Error('Copilot sent an invalid Content-Length');
      }
      if (buffer.length < frameEnd) break;

      const response = JSON.parse(buffer.subarray(headerEnd + 4, frameEnd).toString('utf8'));
      buffer = buffer.subarray(frameEnd);
      if (response.id !== 1) continue;
      const message = response.result?.message;
      if (response.jsonrpc !== '2.0' || response.error ||
          (message !== expectedMessage && message !== `pong: ${expectedMessage}`) ||
          response.result?.protocolVersion !== COPILOT_PROTOCOL_VERSION) {
        throw new Error(`Unexpected Copilot ping response: ${JSON.stringify(response)}`);
      }
      return response.result;
    }
  }
  throw new Error('Copilot exited before answering ping');
}

export async function runCopilotPingHandshake(command, prefixArgs = []) {
  const scratch = await mkdtemp(join(tmpdir(), 'copilot-release-smoke-'));
  const options = {
    cwd: scratch,
    env: {
      PATH: process.env.PATH,
      HOME: scratch,
      COPILOT_HOME: scratch,
      COPILOT_DISABLE_KEYTAR: '1',
      COPILOT_AUTO_UPDATE: 'false',
      COPILOT_TELEMETRY_DISABLED: 'true',
    },
  };
  try {
    await promisify(execFile)(command, [...prefixArgs, '--version'], {
      ...options, timeout: COPILOT_TIMEOUT_MS, killSignal: 'SIGKILL',
    });

    const child = spawn(command, [...prefixArgs, ...COPILOT_SERVER_ARGS], {
      ...options, stdio: ['pipe', 'pipe', 'inherit'],
    });
    const closed = new Promise((done) => child.once('close', done));
    const message = 'lucidos-release-smoke';
    const body = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ping', params: { message } });
    const timer = setTimeout(() => child.kill('SIGKILL'), COPILOT_TIMEOUT_MS);
    try {
      const failed = new Promise((_, reject) => {
        child.once('error', reject);
        child.stdin.on('error', reject);
      });
      child.stdin.write(`Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`);
      return await Promise.race([readCopilotPing(child.stdout, message), failed]);
    } finally {
      clearTimeout(timer);
      child.kill('SIGKILL');
      await closed;
    }
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}

async function main(argv) {
  const [command, ...rest] = argv;
  if (command === 'validate') {
    const [agent, version, artifactUrl, sha256] = rest;
    const valid = validateSmokeInputs({ agent, version, artifactUrl, sha256 });
    process.stdout.write(`${JSON.stringify(valid)}\n`);
    return;
  }
  if (command === 'codex-init') {
    const [binary] = rest;
    if (!binary) {
      throw new Error('usage: agent_release_smoke.mjs codex-init <codex-binary>');
    }
    const result = await runCodexInitializeHandshake(binary);
    process.stdout.write(`${JSON.stringify(result)}\n`);
    return;
  }
  if (command === 'copilot-ping') {
    const [binary] = rest;
    if (!binary) {
      throw new Error('usage: agent_release_smoke.mjs copilot-ping <copilot-binary>');
    }
    const result = await runCopilotPingHandshake(resolve(binary));
    process.stdout.write(`${JSON.stringify(result)}\n`);
    return;
  }
  throw new Error('usage: agent_release_smoke.mjs <validate|codex-init|copilot-ping> ...');
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(`ERROR: ${error.message}\n`);
    process.exitCode = 1;
  });
}
