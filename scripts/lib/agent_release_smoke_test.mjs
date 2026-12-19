import assert from 'node:assert/strict';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { runCodexInitializeHandshake, runCopilotPingHandshake, validateSmokeInputs } from './agent_release_smoke.mjs';

const VALID_SHA = 'a'.repeat(64);

test('accepts official upstream URLs for all four coding agents', () => {
  const claude = validateSmokeInputs({
    agent: 'claude-code',
    version: '2.3.4',
    artifactUrl: 'https://storage.googleapis.com/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases/2.3.4/darwin-arm64/claude',
    sha256: VALID_SHA.toUpperCase(),
  });
  assert.equal(claude.sha256, VALID_SHA);

  validateSmokeInputs({
    agent: 'codex',
    version: '0.174.0',
    artifactUrl: 'https://github.com/openai/codex/releases/download/rust-v0.174.0/codex-package-aarch64-apple-darwin.tar.gz',
    sha256: VALID_SHA,
  });

  validateSmokeInputs({
    agent: 'pi',
    version: '1.7.0',
    artifactUrl: 'https://github.com/earendil-works/pi/releases/download/v1.7.0/pi-darwin-arm64.tar.gz',
    sha256: VALID_SHA,
  });

  validateSmokeInputs({
    agent: 'copilot',
    version: '1.2.3',
    artifactUrl: 'https://github.com/github/copilot-cli/releases/download/v1.2.3/copilot-darwin-arm64.tar.gz',
    sha256: VALID_SHA,
  });
});

test('refuses off-host, cross-repo, insecure, traversal, and malformed inputs', () => {
  const badCases = [
    {
      agent: 'claude-code',
      version: '2.3.4',
      artifactUrl: 'https://example.com/claude',
      sha256: VALID_SHA,
    },
    {
      agent: 'codex',
      version: '0.174.0',
      artifactUrl: 'https://github.com/attacker/codex/releases/download/rust-v0.174.0/codex.tar.gz',
      sha256: VALID_SHA,
    },
    {
      agent: 'codex',
      version: '0.174.0',
      artifactUrl: 'http://github.com/openai/codex/releases/download/rust-v0.174.0/codex.tar.gz',
      sha256: VALID_SHA,
    },
    {
      agent: 'claude-code',
      version: '2.3.4',
      artifactUrl: 'https://storage.googleapis.com/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases/%2e%2e/other/claude',
      sha256: VALID_SHA,
    },
    {
      agent: 'codex',
      version: '0.174.0',
      artifactUrl: 'https://user@github.com/openai/codex/releases/download/rust-v0.174.0/codex.tar.gz',
      sha256: VALID_SHA,
    },
    {
      agent: 'codex',
      version: 'not-a-version',
      artifactUrl: 'https://github.com/openai/codex/releases/download/rust-v0.174.0/codex.tar.gz',
      sha256: VALID_SHA,
    },
    {
      agent: 'codex',
      version: '0.174.0',
      artifactUrl: 'https://github.com/openai/codex/releases/download/rust-v0.174.0/codex.tar.gz',
      sha256: 'short',
    },
    {
      agent: 'copilot',
      version: '1.2.3',
      artifactUrl: 'https://github.com/github/copilot-cli/releases/download/v1.2.4/copilot-darwin-arm64.tar.gz',
      sha256: VALID_SHA,
    },
    {
      agent: 'copilot',
      version: '1.2.3',
      artifactUrl: 'https://github.com/github/copilot-cli/releases/download/v1.2.3/copilot-linux-arm64.tar.gz',
      sha256: VALID_SHA,
    },
  ];
  for (const input of badCases) {
    assert.throws(() => validateSmokeInputs(input));
  }
});

test('codex initialize handshake succeeds against the fake codex app-server', async () => {
  const fakeCodex = fileURLToPath(new URL('../../crates/lucidos-app/e2e/fake-codex/codex.mjs', import.meta.url));
  const result = await runCodexInitializeHandshake(process.execPath, [fakeCodex, 'app-server']);
  assert.equal(typeof result.userAgent, 'string');
});

test('Copilot responds to SDK ping without credentials', async () => {
  const fakeCopilot = fileURLToPath(new URL('../../crates/lucidos-app/e2e/fake-copilot/copilot.mjs', import.meta.url));
  const result = await runCopilotPingHandshake(process.execPath, [fakeCopilot]);
  assert.equal(result.message, 'lucidos-release-smoke');
});

function copilotPingReply(overrides = {}, resultOverrides = {}) {
  const script = `
    if (!process.argv.includes('--version')) {
      process.stdin.once('data', (request) => {
        const { id, params } = JSON.parse(request.toString().split('\\r\\n\\r\\n')[1]);
        const body = JSON.stringify({
          jsonrpc: '2.0', id,
          result: { message: 'pong: ' + params.message, protocolVersion: 4, ...${JSON.stringify(resultOverrides)} },
          ...${JSON.stringify(overrides)},
        });
        process.stdout.write('Content-Length: ' + Buffer.byteLength(body) + '\\r\\n\\r\\n' + body);
      });
    }
  `;
  return runCopilotPingHandshake(process.execPath, ['-e', script, '--']);
}

test('accepts the pong-prefixed Copilot SDK echo', async () => {
  const result = await copilotPingReply();
  assert.equal(result.message, 'pong: lucidos-release-smoke');
});

test('rejects invalid Copilot SDK ping replies', async () => {
  for (const [overrides, resultOverrides] of [
    [{ jsonrpc: '1.0' }, {}],
    [{ error: { code: -32603, message: 'Internal error' } }, {}],
    [{}, { protocolVersion: 3 }],
    [{}, { message: 'pong: unrelated' }],
  ]) {
    await assert.rejects(copilotPingReply(overrides, resultOverrides), /Unexpected Copilot ping response/);
  }
});
