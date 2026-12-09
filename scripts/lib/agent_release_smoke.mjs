import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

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
  throw new Error('usage: agent_release_smoke.mjs <validate|codex-init> ...');
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(`ERROR: ${error.message}\n`);
    process.exitCode = 1;
  });
}
