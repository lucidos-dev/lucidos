import { execFileSync, spawn } from 'node:child_process';
import { existsSync, openSync, readFileSync, writeFileSync } from 'node:fs';
import { request as httpsRequest } from 'node:https';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const LIFECYCLE = resolve(dirname(fileURLToPath(import.meta.url)), '../../../../scripts/lib/stage_runtime_packaged_lifecycle.py');

export function freePort() {
  return new Promise((resolvePort, reject) => {
    const server = createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolvePort(port));
    });
  });
}

export class DisposableService {
  constructor({ appBin, scope, port, log }) {
    Object.assign(this, { appBin, scope, port, log, origin: `https://127.0.0.1:${port}` });
    this.child = null;
  }

  start({ resume = false } = {}) {
    const env = { PATH: '/usr/bin:/bin:/usr/sbin:/sbin' };
    if (process.env.LUCIDOS_AGENT_SANDBOXED === '1') env.LUCIDOS_AGENT_SANDBOXED = '1';
    const role = resume ? '--disposable-resume' : '--disposable-service';
    const out = openSync(this.log, 'a');
    this.child = spawn(this.appBin, [role, this.scope, String(this.port)], { env, stdio: ['ignore', out, out] });
    this.exit = new Promise(done => this.child.once('exit', (code, signal) => done({ code, signal })));
    this.startedAt = Date.now();
    return this;
  }

  get localToken() {
    return readFileSync(join(this.scope, 'private/local-token'), 'utf8').trim();
  }

  fetch(path, { method = 'GET', body, headers = {}, token = true } = {}) {
    const auth = token ? { 'x-lucidos-local-token': this.localToken } : {};
    const payload = body === undefined ? null : Buffer.isBuffer(body) ? body : Buffer.from(JSON.stringify(body));
    const type = payload && !Buffer.isBuffer(body) ? { 'content-type': 'application/json' } : {};
    return new Promise((done, reject) => {
      const request = httpsRequest(`${this.origin}${path}`, {
        method,
        ca: readFileSync(join(this.scope, 'loopback-ca.pem')),
        headers: { ...auth, ...type, ...headers },
      }, response => {
        const chunks = [];
        response.on('data', chunk => chunks.push(chunk));
        response.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8');
          let json = null;
          try { json = JSON.parse(text); } catch { json = null; }
          done({ status: response.statusCode, headers: response.headers, text, json });
        });
      });
      request.on('error', reject);
      request.end(payload ?? undefined);
    });
  }

  async waitHealthy(timeoutMs = 60_000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (this.child.exitCode !== null) throw new Error(`service exited during boot (${this.child.exitCode}); see ${this.log}`);
      const health = await this.fetch('/~/api/v1/health', { token: false }).catch(() => null);
      if (health?.status === 200) return Date.now() - this.startedAt;
      await new Promise(done => setTimeout(done, 250));
    }
    throw new Error(`gateway health timed out; see ${this.log}`);
  }

  owned() {
    return JSON.parse(execFileSync('python3', [LIFECYCLE, 'snapshot', this.scope, String(this.port)], { encoding: 'utf8' }));
  }

  snapshot() {
    const file = join(dirname(this.scope), `${Date.now()}-owned.json`);
    writeFileSync(file, JSON.stringify(this.owned()));
    return file;
  }

  async stop() {
    const started = Date.now();
    const evidence = this.snapshot();
    this.child.kill('SIGTERM');
    const { code, signal } = await this.exit;
    this.child = null;
    execFileSync('python3', [LIFECYCLE, 'verify', this.scope, evidence], { stdio: 'inherit' });
    if (code !== 0) throw new Error(`controller failed during graceful stop (code ${code}, signal ${signal})`);
    if (!existsSync(join(this.scope, 'released'))) throw new Error(`supervisor wrote no verified release; see ${this.log}`);
    return Date.now() - started;
  }
}
