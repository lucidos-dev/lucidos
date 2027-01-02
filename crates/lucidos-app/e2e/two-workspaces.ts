import { execFileSync, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync } from 'node:fs';
import { createServer, request as httpRequest, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { connect, type AddressInfo } from 'node:net';
import { basename, dirname, join } from 'node:path';
import { E2E_WORKSPACE, readAddress } from './address';
import { databaseUrl, getDbName, psqlIn } from './db-helpers';
import { test as base } from './fixtures';
import { HEADER_GATEWAY_STAMP, deviceStamp, signDeviceStamp } from './harnessStamp';

export { expect } from './fixtures';

const HEADER_DEVICE_ID = 'x-lucidos-device-id';
const HEADER_GENERATION = 'x-lucidos-restore-generation';

export const HOME = 'alpha';
export const LOCAL = 'bravo';
export const PAIRED = 'bravo@cloud';
const PREVIEW_META = '<meta name="lucidos-frontend-preview" content="true">';
export const PAGE_DEVICE = 'e2e-two-workspaces-page';
export const RELAYED_DEVICE = `cloud:${PAGE_DEVICE}`;

interface Engine {
  port: number;
  database: string;
  stamp: (deviceId: string) => string | null;
}

export interface SeenRequest {
  route: string;
  method: string;
  path: string;
  deviceId: string | null;
  generation: string | null;
}

type Answer = (path: string) => { status?: number; json: unknown } | 'refuse' | undefined;

function json(res: ServerResponse, status: number, body: unknown): void {
  res.writeHead(status, { 'content-type': 'application/json' });
  res.end(JSON.stringify(body));
}

export class TwoWorkspaceGateway {
  readonly seen: SeenRequest[] = [];
  origin = '';
  asPreview = false;
  private readonly answers = new Map<string, Answer>();
  private readonly healthChanges = new Map<string, object>();
  private readonly held: { route: string; path: RegExp; until: Promise<void> }[] = [];
  private readonly open = new Map<ServerResponse, string>();
  private readonly server: Server;

  constructor(private readonly engines: Readonly<Record<string, Engine>>) {
    this.server = createServer((req, res) => { void this.serve(req, res); });
    this.server.on('upgrade', (req, socket, head) => {
      const routed = this.routed(req.url ?? '/');
      if (!routed) { socket.destroy(); return; }
      const upstream = connect(routed.engine.port, '127.0.0.1', () => {
        const headers = this.forwarded(req, routed.route, routed.engine);
        const lines = Object.entries(headers).map(([name, value]) => `${name}: ${value}`);
        upstream.write(`${req.method} ${routed.path} HTTP/1.1\r\n${lines.join('\r\n')}\r\n\r\n`);
        upstream.write(head);
        socket.pipe(upstream).pipe(socket);
      });
      upstream.on('error', () => socket.destroy());
      socket.on('error', () => upstream.destroy());
    });
  }

  async start(): Promise<void> {
    await new Promise<void>((resolve) => { this.server.listen(0, '127.0.0.1', resolve); });
    this.origin = `http://localhost:${(this.server.address() as AddressInfo).port}`;
  }

  async stop(): Promise<void> {
    this.server.closeAllConnections();
    await new Promise<void>((resolve) => { this.server.close(() => resolve()); });
  }

  reset(): void {
    this.seen.length = 0;
    this.answers.clear();
    this.healthChanges.clear();
    this.held.length = 0;
    this.asPreview = false;
  }

  answer(route: string, answer: Answer | null): void {
    if (answer) this.answers.set(route, answer);
    else this.answers.delete(route);
  }

  changeHealth(route: string, fields: object): void {
    this.healthChanges.set(route, fields);
  }

  stopAnswering(route: string): void {
    this.answer(route, () => 'refuse');
    this.cutConnections(route);
  }

  cutConnections(route: string): void {
    for (const [res, name] of this.open) if (name === route) res.destroy();
  }

  hold(route: string, path: RegExp): () => void {
    let release!: () => void;
    const until = new Promise<void>((resolve) => { release = resolve; });
    this.held.push({ route, path, until });
    return release;
  }

  requestsTo(route: string, since = 0): SeenRequest[] {
    return this.seen.slice(since).filter((request) => request.route === route);
  }

  private routed(url: string): { route: string; path: string; engine: Engine } | null {
    const match = /^\/([^/?]+)(\/.*)?$/.exec(url);
    if (!match) return null;
    const route = decodeURIComponent(match[1]);
    const engine = this.engines[route];
    return engine ? { route, path: match[2] ?? '/', engine } : null;
  }

  private forwarded(req: IncomingMessage, route: string, engine: Engine): Record<string, string> {
    const headers: Record<string, string> = {};
    for (const [name, value] of Object.entries(req.headers)) {
      if (value !== undefined && name !== HEADER_GATEWAY_STAMP) headers[name] = String(value);
    }
    headers.host = `localhost:${engine.port}`;
    if (headers.origin) headers.origin = `http://localhost:${engine.port}`;
    delete headers['accept-encoding'];
    if (headers[HEADER_DEVICE_ID]) {
      if (route.includes('@')) headers[HEADER_DEVICE_ID] = RELAYED_DEVICE;
      const stamp = engine.stamp(headers[HEADER_DEVICE_ID]);
      if (stamp) headers[HEADER_GATEWAY_STAMP] = stamp;
    }
    return headers;
  }

  private async serve(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = req.url ?? '/';
    if (url.startsWith('/~/')) {
      this.serveGateway(url, res);
      return;
    }
    const routed = this.routed(url);
    if (!routed) {
      json(res, 404, { error: 'no such workspace' });
      return;
    }
    const { route, path, engine } = routed;
    const header = (name: string) => (req.headers[name] as string | undefined) ?? null;
    this.seen.push({
      route, method: req.method ?? 'GET', path,
      deviceId: header(HEADER_DEVICE_ID), generation: header(HEADER_GENERATION),
    });
    this.open.set(res, route);
    res.on('close', () => { this.open.delete(res); });
    for (const hold of this.held) if (hold.route === route && hold.path.test(path)) await hold.until;
    const answer = this.answers.get(route)?.(path);
    if (answer === 'refuse') {
      res.destroy();
      return;
    }
    if (answer) {
      json(res, answer.status ?? 200, answer.json);
      return;
    }
    if (route.includes('@') && path === '/api/v1/devices/caller') {
      json(res, 200, { device_id: RELAYED_DEVICE });
      return;
    }
    this.proxy(req, res, route, path, engine);
  }

  private proxy(req: IncomingMessage, res: ServerResponse, route: string, path: string, engine: Engine): void {
    const upstream = httpRequest(
      { host: '127.0.0.1', port: engine.port, method: req.method, path, headers: this.forwarded(req, route, engine) },
      (answered) => {
        const health = path === '/api/v1/health' ? this.healthChanges.get(route) : undefined;
        const page = String(answered.headers['content-type'] ?? '').startsWith('text/html') && !path.startsWith('/api/');
        if (!page && !health) {
          res.writeHead(answered.statusCode ?? 502, answered.headers);
          answered.pipe(res);
          return;
        }
        const chunks: Buffer[] = [];
        answered.on('data', (chunk: Buffer) => chunks.push(chunk));
        answered.on('end', () => {
          const body = Buffer.concat(chunks).toString('utf8');
          if (health) {
            json(res, answered.statusCode ?? 502, { ...JSON.parse(body), ...health });
            return;
          }
          const html = body
            .replace(/<base\s[^>]*>/g, '')
            .replace('<head>', `<head>${this.asPreview ? PREVIEW_META : ''}<base href="/${route}/">`);
          const headers = { ...answered.headers };
          delete headers['content-length'];
          delete headers['transfer-encoding'];
          res.writeHead(answered.statusCode ?? 200, headers);
          res.end(html);
        });
      },
    );
    upstream.on('error', () => res.destroy());
    res.on('close', () => upstream.destroy());
    req.pipe(upstream);
  }

  private serveGateway(url: string, res: ServerResponse): void {
    const path = url.split('?')[0];
    if (path === '/~/api/v1/auth/session') {
      json(res, 200, { paired: true, local: true, device_id: PAGE_DEVICE });
    } else if (path === '/~/api/v1/control/workspaces') {
      json(res, 200, {
        workspaces: [HOME, LOCAL].map((id) => ({
          id, name: id, path: `/workspaces/${id}`, port: this.engines[id].port, running: true,
        })),
      });
    } else json(res, 404, { error: 'not here' });
  }
}

function runningEngineBinary(): string {
  const pid = readFileSync(join(E2E_WORKSPACE, '.lucidos/engine.pid'), 'utf8').trim();
  return execFileSync('ps', ['-o', 'command=', '-p', pid], { encoding: 'utf8' }).trim();
}

async function freePort(): Promise<number> {
  const probe = createServer();
  await new Promise<void>((resolve) => { probe.listen(0, '127.0.0.1', resolve); });
  const { port } = probe.address() as AddressInfo;
  await new Promise<void>((resolve) => { probe.close(() => resolve()); });
  return port;
}

async function startSecondEngine(): Promise<Engine & { stop: () => Promise<void> }> {
  const workspace = mkdtempSync(join(dirname(E2E_WORKSPACE), 'e2e-second-'));
  const name = basename(workspace);
  const database = `lucidos_${name}`;
  const port = await freePort();
  const key = randomBytes(32).toString('hex');
  psqlIn('postgres', `CREATE DATABASE "${database}"`);
  psqlIn('postgres', `ALTER DATABASE "${database}" SET synchronous_commit = off`);

  const env: NodeJS.ProcessEnv = {
    ...process.env,
    WORKSPACE: workspace,
    WORKSPACE_PATH: workspace,
    LUCIDOS_WORKSPACE: workspace,
    DATABASE_URL: databaseUrl(database),
    LUCIDOS_API_PORT: String(port),
    LUCIDOS_STAMP_KEY_ON_STDIN: '1',
  };
  delete env.LUCIDOS_WORKSPACE_ID;
  delete env.LUCIDOS_GATEWAY_PORT;
  mkdirSync(join(workspace, '.lucidos'), { recursive: true });
  const logPath = join(workspace, '.lucidos/engine.log');
  const log = openSync(logPath, 'a');
  const engine = spawn(runningEngineBinary(), [], { env, stdio: ['pipe', log, log] });
  closeSync(log);
  engine.stdin!.end(`${key}\n`);
  const exited = new Promise<void>((resolve) => { engine.once('exit', () => resolve()); });
  const stop = async () => {
    engine.kill('SIGUSR1');
    const lastResort = setTimeout(() => engine.kill('SIGKILL'), 12_000);
    await exited;
    clearTimeout(lastResort);
    psqlIn('postgres', `DROP DATABASE IF EXISTS "${database}" WITH (FORCE)`);
    rmSync(workspace, { recursive: true, force: true });
  };

  const deadline = Date.now() + 90_000;
  while (!await fetch(`http://127.0.0.1:${port}/api/v1/health`).then((answer) => answer.ok, () => false)) {
    if (engine.exitCode !== null || Date.now() > deadline) {
      const tail = readFileSync(logPath, 'utf8').slice(-4_000);
      await stop();
      throw new Error(`The second e2e engine did not start:\n${tail}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  psqlIn(database, `INSERT INTO preferences (key, value) VALUES ('memory_module', 'classic'), ('mobile_dynamic_bars', 'false')
    ON CONFLICT (key, COALESCE(device_id, '')) DO NOTHING`);
  return {
    port, database, stop,
    stamp: (deviceId) => signDeviceStamp(key, name, deviceId, Math.floor(Date.now() / 1000)),
  };
}

export interface Workspaces {
  gateway: TwoWorkspaceGateway;
  homeDb: string;
  secondDb: string;
}

export const test = base.extend<{ workspaces: Workspaces }, { bothEngines: Workspaces }>({
  // eslint-disable-next-line no-empty-pattern
  bothEngines: [async ({}, use) => {
    const second = await startSecondEngine();
    const home: Engine = { port: readAddress().port, database: getDbName(), stamp: deviceStamp };
    const gateway = new TwoWorkspaceGateway({ [HOME]: home, [LOCAL]: second, [PAIRED]: second });
    await gateway.start();
    try {
      await use({ gateway, homeDb: home.database, secondDb: second.database });
    } finally {
      await gateway.stop();
      await second.stop();
    }
  }, { scope: 'worker', timeout: 150_000 }],
  workspaces: async ({ bothEngines }, use) => {
    bothEngines.gateway.reset();
    await use(bothEngines);
  },
});
