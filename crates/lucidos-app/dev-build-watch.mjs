
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync, watch } from 'node:fs';
import { createRequire } from 'node:module';
import { basename, dirname, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { BUILD_ID_ENV, publishedBuildId, restoreLastGoodDist } from './atomic-dist.mjs';

const APP_DIR = dirname(fileURLToPath(import.meta.url));
export const PROJECT_DIR = resolve(APP_DIR, '../..');

export function sourceStoreOf(projectDir) {
  const store = dirname(projectDir);
  return basename(projectDir) === 'frontend' && existsSync(resolve(store, 'trusted.json')) ? store : null;
}

const STORE = sourceStoreOf(PROJECT_DIR);
const DEPS_STATE = resolve(PROJECT_DIR, 'scripts/deps-state.sh');
const IDENTITY = resolve(PROJECT_DIR, 'scripts/lib/build_watch_identity.sh');
const STATE_DIR = resolve(APP_DIR, '.build-watch');
const STATUS_FILE = resolve(STATE_DIR, 'status.json');
const EXIT_FILE = resolve(STATE_DIR, 'exit.json');
const FIRST_BUILD_FILE = resolve(STATE_DIR, 'first-build.json');
const CHILDREN_FILE = resolve(STATE_DIR, 'children');
const DEBOUNCE_MS = 200;
const POLL_MS = 10_000;
const PROBE_TIMEOUT_MS = 5_000;
const WAITS_FOR_ENGINE = 5;

export const DEV_BUILD_WATCH_ENV = 'LUCIDOS_DEV_BUILD_WATCH';
export const BUDGET_LINE_PREFIX = 'lucidos-chunk-budget ';

const ERROR_TAIL_BYTES = 8000;

export const watchDirs = [
  resolve(APP_DIR, 'src'),
  resolve(APP_DIR, 'public'),
  resolve(APP_DIR, 'vite'),
  resolve(APP_DIR, '../../packages/lucidos-sdk/src'),
];
export const watchFiles = [
  resolve(APP_DIR, 'index.html'),
  resolve(APP_DIR, 'vite.config.ts'),
  resolve(APP_DIR, 'atomic-dist.mjs'),
  resolve(APP_DIR, 'package.json'),
  resolve(PROJECT_DIR, 'package.json'),
  resolve(PROJECT_DIR, 'package-lock.json'),
];


export function alertTransition(prevOk, nextOk) {
  if (prevOk === null) return nextOk ? null : 'broken';
  if (prevOk === nextOk) return null;
  return nextOk ? 'recovered' : 'broken';
}

export const BROKEN_ALERT_GRACE_MS = 30_000;

export function createBuildAlerts({ raise, setTimer, clearTimer, buildRunning, graceMs = BROKEN_ALERT_GRACE_MS }) {
  let lastOk = null;
  let latestError = null;
  let held = null;
  const announceBroken = () => {
    if (buildRunning()) {
      held = setTimer(announceBroken, graceMs);
      return;
    }
    held = null;
    raise({
      title: 'Frontend build is failing',
      message: `Nothing new is being served from this checkout until it builds. ${latestError ?? ''}`,
    });
  };
  return {
    record(ok, error) {
      const transition = alertTransition(lastOk, ok);
      lastOk = ok;
      if (!ok) latestError = error;
      if (transition === 'broken') {
        held = setTimer(announceBroken, graceMs);
      } else if (transition === 'recovered') {
        if (held !== null) {
          clearTimer(held);
          held = null;
        } else {
          raise({ title: 'Frontend build is green again', message: 'The checkout is publishing again.' });
        }
      }
    },
  };
}

export function firstErrorLine(output) {
  const lines = output.split('\n').map((l) => l.trimEnd()).filter((l) => l.trim() !== '');
  const marker = lines.findIndex((l) => l.startsWith('error during build:'));
  if (marker !== -1 && lines[marker + 1]) return lines[marker + 1].trim();
  const cross = lines.find((l) => l.startsWith('✗'));
  if (cross) return cross.trim();
  return lines.length ? lines[lines.length - 1].trim() : 'the build failed with no output';
}

export function buildStatusRecord({ ok, at, error, stage, buildId, chunkBudgets }) {
  return {
    ok,
    at,
    error: ok ? null : (error ?? null),
    stage: ok ? null : (stage ?? 'build'),
    build_id: buildId ?? null,
    chunkBudgets: chunkBudgets ?? {},
  };
}

export function firstBuildRecord({ pid, ok, at, stage, buildId }) {
  return { pid, ok, at, stage: ok ? null : (stage ?? 'build'), build_id: buildId ?? null };
}

export function publishOutcome(exitOk, buildId, published) {
  if (!exitOk) return 'failed';
  return published === buildId ? 'ok' : 'unpublished';
}

export const IGNORED_SIGNALS = ['SIGTERM'];
export const STOP_SIGNALS = ['SIGUSR2', 'SIGINT', 'SIGHUP'];

export function buildChildOutcome(code, signal) {
  if (signal) return 'killed';
  return code === 0 ? 'ok' : 'failed';
}

export function repeatedFailureAction(failuresInRow) {
  return failuresInRow === 1 ? 'retry' : 'report';
}

export function buildChildEnv(baseEnv, watcherPid, buildId) {
  return {
    ...baseEnv,
    LUCIDOS_ATOMIC_DIST: '1',
    [DEV_BUILD_WATCH_ENV]: String(watcherPid),
    [BUILD_ID_ENV]: buildId,
  };
}

export function budgetFromLine(line) {
  if (!line.startsWith(BUDGET_LINE_PREFIX)) return null;
  try {
    const { budget, label, subject, bytes, budgetBytes } = JSON.parse(line.slice(BUDGET_LINE_PREFIX.length));
    if (typeof budget !== 'string' || typeof label !== 'string' || typeof subject !== 'string') return null;
    if (!Number.isFinite(bytes) || !Number.isFinite(budgetBytes)) return null;
    return { budget, label, subject, bytes, budgetBytes, overBudget: bytes > budgetBytes };
  } catch {
    return null;
  }
}

export function budgetAlert(transition, measured) {
  const kb = (bytes) => `${(bytes / 1000).toFixed(2)} kB`;
  if (transition === 'broken') {
    return {
      title: `${measured.label} is over its budget`,
      message: `${measured.subject} is ${kb(measured.bytes)}, over ${kb(measured.budgetBytes)}. `
        + 'This checkout still serves it, but every other build now fails. See ADR 0436.',
    };
  }
  return {
    title: `${measured.label} is back within its budget`,
    message: `${measured.subject} is ${kb(measured.bytes)}, within ${kb(measured.budgetBytes)}.`,
  };
}

export function budgetAlerts(within, chunkBudgets) {
  const next = { ...within };
  const alerts = [];
  for (const measured of Object.values(chunkBudgets)) {
    const transition = alertTransition(within[measured.budget] ?? null, !measured.overBudget);
    next[measured.budget] = !measured.overBudget;
    if (transition) alerts.push(budgetAlert(transition, measured));
  }
  return { alerts, within: next };
}

export function gitInputPaths(projectDir, absolutePaths) {
  return absolutePaths.map((p) => relative(projectDir, p).split(sep).join('/'));
}

export function pollAction({ built, current, eventSinceBuild }) {
  if (built === null || current === null) return 'none';
  if (built === current || eventSinceBuild) return 'none';
  return 'rearm-and-build';
}

export function storePollAction({ built, current, building, lastOk, currentHasFolder }) {
  if (current === null || building) return 'none';
  if (current !== built) return 'build';
  return !lastOk && currentHasFolder ? 'build' : 'none';
}

export function storeFailure(record, buildId, tail) {
  if (record?.build_id === buildId && record.state === 'failed') {
    return { error: record.error, stage: record.stage };
  }
  return { error: firstErrorLine(tail), stage: 'build' };
}

function log(message) {
  console.log(`[dev-build-watch] ${message}`);
}

function depsState(arg) {
  try {
    const out = spawnSync('bash', [DEPS_STATE, arg], { encoding: 'utf8' });
    if (out.status !== 0 || typeof out.stdout !== 'string') return null;
    return out.stdout.trim();
  } catch {
    return null;
  }
}

function recordChild(pid) {
  if (!pid) return;
  try {
    const out = spawnSync('bash', [IDENTITY, 'token', String(pid)], {
      encoding: 'utf8',
      timeout: PROBE_TIMEOUT_MS,
    });
    const token = typeof out.stdout === 'string' ? out.stdout.trim() : '';
    if (out.status !== 0 || token === '') {
      log(`could not read the start token of child ${pid}, so a stop cannot reach it`);
      return;
    }
    mkdirSync(STATE_DIR, { recursive: true });
    const tmp = `${CHILDREN_FILE}.${process.pid}.tmp`;
    writeFileSync(tmp, `${pid} ${token}\n`);
    renameSync(tmp, CHILDREN_FILE);
  } catch (err) {
    log(`could not record child ${pid}: ${err.message}`);
  }
}

function runInstall(root) {
  return new Promise((settle) => {
    let installer;
    try {
      installer = spawn('npm', ['ci'], { cwd: root, stdio: 'inherit' });
    } catch (err) {
      settle({ code: null, signal: null, error: err.message });
      return;
    }
    child = installer;
    recordChild(installer.pid);
    installer.once('error', (err) => settle({ code: null, signal: null, error: err.message }));
    installer.once('exit', (code, signal) => settle({ code, signal, error: null }));
  });
}

async function ensureDeps() {
  const want = depsState('fingerprint');
  const stampPath = depsState('stamp-path');
  if (want === null || stampPath === null) return null;

  let have = null;
  try {
    have = readFileSync(stampPath, 'utf8').trim();
  } catch {
    have = null;
  }
  if (have === want) return null;

  const root = depsState('install-root');
  if (root === null) return null;
  log('dependencies changed, running npm ci');
  const { code, signal, error } = await runInstall(root);
  child = null;
  if (error) return `could not start npm ci: ${error}`;
  if (buildChildOutcome(code, signal) === 'killed') return `npm ci was killed by ${signal}`;
  if (code !== 0) return `npm ci failed (exit ${code})`;
  try {
    writeFileSync(stampPath, `${want}\n`);
  } catch {
  }
  log('dependencies installed');
  return null;
}

function raiseAlert({ title, message }) {
  const cli = process.env.LUCIDOS_CLI_BIN;
  const workspace = process.env.LUCIDOS_WORKSPACE;
  if (!cli || !workspace) {
    log(`no alert sent (${!cli ? 'LUCIDOS_CLI_BIN' : 'LUCIDOS_WORKSPACE'} unset)`);
    return;
  }
  try {
    const child = spawn(cli, ['notify', '--title', title, '--message', message], {
      stdio: 'ignore',
      detached: true,
    });
    child.on('error', (err) => log(`alert failed: ${err.message}`));
    child.unref();
  } catch (err) {
    log(`alert failed: ${err.message}`);
  }
}

function inputsFingerprint() {
  try {
    const out = spawnSync(
      'git',
      ['ls-tree', 'HEAD', '--', ...gitInputPaths(PROJECT_DIR, [...watchDirs, ...watchFiles])],
      { cwd: PROJECT_DIR, encoding: 'utf8', timeout: PROBE_TIMEOUT_MS },
    );
    if (out.status !== 0 || typeof out.stdout !== 'string' || out.stdout === '') return null;
    return out.stdout;
  } catch {
    return null;
  }
}

function storeTarget() {
  try {
    const checkout = readFileSync(resolve(STORE, 'checkout'), 'utf8');
    const out = spawnSync(resolve(STORE, 'bin/lucidos-source-store'), ['target', checkout], {
      cwd: STORE,
      encoding: 'utf8',
      timeout: PROBE_TIMEOUT_MS,
    });
    return out.status === 0 ? out.stdout.trim() || null : null;
  } catch {
    return null;
  }
}

function storeBuildRecord() {
  try {
    return JSON.parse(readFileSync(resolve(STORE, 'frontend-build.json'), 'utf8'));
  } catch {
    return null;
  }
}

let building = false;
let lastOk = false;
let pending = false;
let child = null;
const buildAlerts = createBuildAlerts({
  raise: raiseAlert,
  setTimer: setTimeout,
  clearTimer: clearTimeout,
  buildRunning: () => building || pending,
});
let budgetsWithin = {};

let firstBuildRecorded = false;

function recordFirstBuild(ok, stage, buildId, at) {
  if (firstBuildRecorded) return;
  firstBuildRecorded = true;
  try {
    const tmp = `${FIRST_BUILD_FILE}.${process.pid}.tmp`;
    writeFileSync(tmp, `${JSON.stringify(firstBuildRecord({ pid: process.pid, ok, at, stage, buildId }))}\n`);
    renameSync(tmp, FIRST_BUILD_FILE);
  } catch (err) {
    log(`could not record the first build: ${err.message}`);
  }
}

function writeOutcome(ok, error, stage, chunkBudgets, buildId) {
  const at = new Date().toISOString();
  try {
    mkdirSync(STATE_DIR, { recursive: true });
    recordFirstBuild(ok, stage, buildId, at);
    writeFileSync(
      STATUS_FILE,
      `${JSON.stringify(
        buildStatusRecord({ ok, at, error, stage, buildId, chunkBudgets }),
        null,
        2,
      )}\n`,
    );
  } catch (err) {
    log(`could not write status: ${err.message}`);
  }
}

function recordOutcome(ok, error, stage, chunkBudgets, buildId) {
  lastOk = ok;
  writeOutcome(ok, error, stage, chunkBudgets, buildId);
  buildAlerts.record(ok, error);

  for (const measured of Object.values(chunkBudgets)) {
    if (!measured.overBudget) continue;
    log(`${measured.label.toUpperCase()} OVER BUDGET: ${measured.subject} is ${measured.bytes} bytes, `
      + `budget ${measured.budgetBytes}. Served anyway; every other build fails on it.`);
  }
  const { alerts, within } = budgetAlerts(budgetsWithin, chunkBudgets);
  budgetsWithin = within;
  for (const alert of alerts) raiseAlert(alert);
}

function buildCommand(buildId) {
  if (STORE) {
    return {
      program: 'bash',
      args: [resolve(PROJECT_DIR, 'scripts/build-store-frontend.sh')],
      env: { ...process.env, [BUILD_ID_ENV]: buildId },
    };
  }
  return { program: process.execPath, args: [viteBin(), 'build'], env: buildChildEnv(process.env, process.pid, buildId) };
}

function viteBin() {
  const require = createRequire(resolve(APP_DIR, 'package.json'));
  return resolve(dirname(require.resolve('vite/package.json')), 'bin/vite.js');
}

let builtFingerprint = null;
let eventSinceBuild = false;

function resetBuild() {
  child = null;
  building = false;
}

function drainPendingBuild() {
  if (pending) {
    pending = false;
    runBuild();
  }
}

export function handleBuildSpawnError(err, buildId, {
  reset = resetBuild,
  record = recordOutcome,
  drain = drainPendingBuild,
} = {}) {
  reset();
  const error = `could not start vite build: ${err.message}`;
  log(error);
  record(false, error, 'build', {}, buildId);
  drain();
}

let installFailures = 0;
let killedBuilds = 0;
let buildCount = 0;

async function runBuild() {
  if (building) { pending = true; return; }
  building = true;
  buildCount += 1;
  const buildId = `${process.pid}-${buildCount}-${Date.now()}`;
  builtFingerprint = STORE ? storeTarget() : inputsFingerprint();
  eventSinceBuild = false;
  const installError = STORE ? null : await ensureDeps();
  if (installError) {
    building = false;
    installFailures += 1;
    if (repeatedFailureAction(installFailures) === 'retry') {
      log(`${installError}; installing again, and no build runs over a half install`);
      runBuild();
      return;
    }
    log(`${installError} again; no build runs over a half install`);
    recordOutcome(false, installError, 'install', {}, buildId);
    drainPendingBuild();
    return;
  }
  installFailures = 0;
  const started = Date.now();

  let command;
  try {
    command = buildCommand(buildId);
  } catch (err) {
    building = false;
    log(`vite build FAILED: cannot resolve vite (${err.message})`);
    recordOutcome(false, `cannot resolve vite: ${err.message}`, 'build', {}, buildId);
    return;
  }

  try {
    child = spawn(command.program, command.args, {
      cwd: APP_DIR,
      env: command.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  } catch (err) {
    handleBuildSpawnError(err, buildId);
    return;
  }
  recordChild(child.pid);
  child.once('error', (err) => handleBuildSpawnError(err, buildId));
  let tail = '';
  let partialLine = '';
  const chunkBudgets = {};
  const measure = (line) => {
    const measured = budgetFromLine(line);
    if (measured) chunkBudgets[measured.budget] = measured;
  };
  const keep = (chunk) => {
    process.stdout.write(chunk);
    tail = (tail + chunk.toString()).slice(-ERROR_TAIL_BYTES);
  };
  const keepStdout = (chunk) => {
    keep(chunk);
    const lines = (partialLine + chunk.toString()).split('\n');
    partialLine = lines.pop() ?? '';
    for (const line of lines) measure(line);
  };
  child.stdout?.on('data', keepStdout);
  child.stderr?.on('data', keep);

  child.on('exit', (code, signal) => {
    resetBuild();
    const outcome = buildChildOutcome(code, signal);
    if (outcome === 'killed') {
      if (restoreLastGoodDist(APP_DIR)) log('restored the last good dist/ from dist.prev');
      killedBuilds += 1;
      if (repeatedFailureAction(killedBuilds) === 'retry') {
        log(`vite build was killed by ${signal}; building again with no source change`);
        pending = false;
        runBuild();
        return;
      }
    } else {
      killedBuilds = 0;
    }
    if (STORE && code === WAITS_FOR_ENGINE) {
      log('the build target waits for the engine build');
      lastOk = false;
      writeOutcome(true, null, null, {}, buildId);
      drainPendingBuild();
      return;
    }
    measure(partialLine);
    const ms = Date.now() - started;
    const published = publishOutcome(outcome === 'ok', buildId, publishedBuildId(APP_DIR));
    const ok = published === 'ok';
    if (published === 'unpublished') {
      log(`vite build exited 0 in ${ms}ms but published no dist/ for build ${buildId}`);
      recordOutcome(false, 'the build published no dist/: its staged output had no index.html', 'publish', chunkBudgets, buildId);
      drainPendingBuild();
      return;
    }
    let failure = { error: `vite build was killed by ${signal} twice in a row`, stage: 'build' };
    if (outcome !== 'killed') failure = storeFailure(STORE && storeBuildRecord(), buildId, tail);
    log(`vite build ${ok ? 'ok' : `FAILED (${outcome === 'killed' ? signal : `exit ${code}`})`} in ${ms}ms`);
    recordOutcome(ok, ok ? null : failure.error, failure.stage, chunkBudgets, buildId);
    drainPendingBuild();
  });
}

let timer = null;
function schedule() {
  eventSinceBuild = true;
  if (timer) clearTimeout(timer);
  timer = setTimeout(runBuild, DEBOUNCE_MS);
}

const watchers = [];

export function handleWatchError(err, {
  stop = stopWatching,
  schedule: rebuild = schedule,
} = {}) {
  log(`watch failed: ${err.message}. Building now and re-creating the watch on the next poll`);
  stop();
  rebuild();
}

function keepWatcher(handle) {
  handle.on('error', (err) => {
    if (watchers.includes(handle)) handleWatchError(err);
  });
  watchers.push(handle);
}

function startWatching() {
  for (const dir of watchDirs) {
    try {
      keepWatcher(watch(dir, { recursive: true }, schedule));
    } catch (err) {
      console.warn(`[dev-build-watch] cannot watch ${dir}: ${err.message}`);
    }
  }
  for (const file of watchFiles) {
    try {
      keepWatcher(watch(file, schedule));
    } catch (err) {
      console.warn(`[dev-build-watch] cannot watch ${file}: ${err.message}`);
    }
  }
}

function stopWatching() {
  for (const w of watchers) { try { w.close(); } catch {  } }
  watchers.length = 0;
}

let probeFailing = false;

function pollStore() {
  const current = storeTarget();
  if (current === null && !probeFailing) log('cannot read the build target of the source store');
  probeFailing = current === null;
  const currentHasFolder = current !== null && existsSync(resolve(STORE, 'dists', current, 'index.html'));
  if (building && current !== null && current !== builtFingerprint) pending = true;
  if (storePollAction({ built: builtFingerprint, current, building, lastOk, currentHasFolder }) !== 'build') return;
  if (current === builtFingerprint) log('another process built the target: the frontend is there');
  runBuild();
}

function watchStoreRecord() {
  try {
    watch(STORE, (_event, name) => {
      if (name === null || name === 'trusted.json') pollStore();
    }).on('error', (err) => log(`the store watch failed, so only the poll is left: ${err.message}`));
  } catch (err) {
    log(`cannot watch the source store, so only the poll is left: ${err.message}`);
  }
}

function pollInputs() {
  if (watchers.length === 0) {
    startWatching();
    if (watchers.length > 0) schedule();
  }
  const current = inputsFingerprint();
  if (current === null) {
    if (!probeFailing) log('cannot read the committed inputs from git, so a deaf watch would go unnoticed');
    probeFailing = true;
    return;
  }
  probeFailing = false;
  if (builtFingerprint === null) {
    builtFingerprint = current;
    return;
  }
  if (pollAction({ built: builtFingerprint, current, eventSinceBuild }) === 'none') return;
  log('committed inputs changed with no file event since the last build: re-creating the watch and building');
  stopWatching();
  startWatching();
  schedule();
}

function recordExit(cause) {
  try {
    mkdirSync(STATE_DIR, { recursive: true });
    writeFileSync(EXIT_FILE, `${JSON.stringify({ at: new Date().toISOString(), cause })}\n`);
  } catch (err) {
    log(`could not record exit: ${err.message}`);
  }
}

function shutdown(cause, code) {
  log(`stopping: ${cause}`);
  recordExit(cause);
  stopWatching();
  if (child) child.kill('SIGTERM');
  process.exit(code);
}

const invokedDirectly = process.argv[1]
  && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (invokedDirectly) {
  for (const signal of IGNORED_SIGNALS) {
    process.on(signal, () => log(`${signal} ignored: the build-watch stops on ${STOP_SIGNALS.join(', ')}`));
  }
  for (const signal of STOP_SIGNALS) {
    process.on(signal, () => shutdown(signal, 0));
  }
  process.on('uncaughtException', (err) => {
    console.error(err?.stack ?? String(err));
    shutdown(String(err?.message ?? err), 1);
  });
  if (restoreLastGoodDist(APP_DIR)) log('restored the last good dist/ from dist.prev');
  runBuild();
  if (STORE) watchStoreRecord();
  else startWatching();
  setInterval(STORE ? pollStore : pollInputs, POLL_MS);
}
