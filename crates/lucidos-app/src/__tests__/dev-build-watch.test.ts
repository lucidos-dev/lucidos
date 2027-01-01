// @ts-expect-error: Node APIs exist at runtime via Vitest, no @types/node in project
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
// @ts-expect-error: Node APIs exist at runtime via Vitest, no @types/node in project
import { tmpdir } from 'node:os';
// @ts-expect-error: Node APIs exist at runtime via Vitest, no @types/node in project
import { join } from 'node:path';
import { describe, it, expect, vi } from 'vitest';
// @ts-expect-error: dev tooling, JS with no type declarations
import * as watcher from '../../dev-build-watch.mjs';
import {
  BUDGET_LINE_PREFIX,
  DEV_BUILD_WATCH_ENV,
  ENTRY_BUDGET,
  FIRST_PAINT_BUDGET,
  budgetLine,
  underDevBuildWatch,
} from '../../vite/chunkBudget';
// @ts-expect-error: dev tooling, JS with no type declarations
import { BUILD_ID_ENV } from '../../atomic-dist.mjs';

const {
  BUDGET_LINE_PREFIX: WATCHER_PREFIX,
  DEV_BUILD_WATCH_ENV: WATCHER_ENV,
  BROKEN_ALERT_GRACE_MS,
  alertTransition,
  handleBuildSpawnError,
  handleWatchError,
  buildChildOutcome,
  repeatedFailureAction,
  IGNORED_SIGNALS,
  STOP_SIGNALS,
  createBuildAlerts,
  budgetAlert,
  budgetAlerts,
  budgetFromLine,
  buildChildEnv,
  firstBuildRecord,
  publishOutcome,
  buildStatusRecord,
  firstErrorLine,
  gitInputPaths,
  pollAction,
  storePollAction,
  storeFailure,
  sourceStoreOf,
  PROJECT_DIR,
  watchDirs,
  watchFiles,
} = watcher;

describe('when a build outcome is announced', () => {
  it('speaks on the way into failing, and on the way out', () => {
    expect(alertTransition(true, false)).toBe('broken');
    expect(alertTransition(false, true)).toBe('recovered');
  });

  it('stays quiet while nothing changed', () => {
    expect(alertTransition(false, false)).toBeNull();
    expect(alertTransition(true, true)).toBeNull();
  });

  it('announces a first build only when it failed', () => {
    expect(alertTransition(null, false)).toBe('broken');
    expect(alertTransition(null, true)).toBeNull();
  });
});

describe('a failure that heals within the grace period', () => {
  function harness() {
    const raised: { title: string; message: string }[] = [];
    const delays: number[] = [];
    const build = { running: false };
    let pendingFire: (() => void) | null = null;
    const alerts = createBuildAlerts({
      raise: (alert: { title: string; message: string }) => raised.push(alert),
      setTimer: (fire: () => void, ms: number) => { pendingFire = fire; delays.push(ms); return 1; },
      clearTimer: () => { pendingFire = null; },
      buildRunning: () => build.running,
    });
    const elapse = () => { const fire = pendingFire; pendingFire = null; fire?.(); };
    return { raised, alerts, elapse, delays, build };
  }

  it('says nothing when the next build is green inside the grace period', () => {
    const { raised, alerts, elapse } = harness();
    alerts.record(true, null);
    alerts.record(false, 'X is not exported');
    alerts.record(true, null);
    elapse();
    expect(raised).toEqual([]);
  });

  it('announces a failure that outlives the grace period, with its latest error', () => {
    const { raised, alerts, elapse } = harness();
    alerts.record(false, 'first error');
    alerts.record(false, 'second error');
    elapse();
    expect(raised).toHaveLength(1);
    expect(raised[0].title).toBe('Frontend build is failing');
    expect(raised[0].message).toContain('second error');
  });

  it('announces the recovery only of a failure it announced', () => {
    const { raised, alerts, elapse } = harness();
    alerts.record(false, 'broken');
    elapse();
    alerts.record(true, null);
    expect(raised.map((a) => a.title)).toEqual([
      'Frontend build is failing',
      'Frontend build is green again',
    ]);
  });

  it('holds the failure for the whole grace period', () => {
    const { alerts, delays } = harness();
    alerts.record(false, 'broken');
    expect(delays).toEqual([BROKEN_ALERT_GRACE_MS]);
  });

  it('waits out a build still running when the grace period ends', () => {
    const { raised, alerts, elapse, delays, build } = harness();
    alerts.record(false, 'broken');
    build.running = true;
    elapse();
    expect(raised).toEqual([]);
    expect(delays).toEqual([BROKEN_ALERT_GRACE_MS, BROKEN_ALERT_GRACE_MS]);
    build.running = false;
    alerts.record(true, null);
    elapse();
    expect(raised).toEqual([]);
  });
});

describe('what a failure says', () => {
  it('takes the line after Rollup names the error', () => {
    const output = [
      'vite v6.4.3 building for production...',
      'transforming...',
      '✗ Build failed in 201ms',
      'error during build:',
      '[vite]: Rollup failed to resolve import "jsqr" from "PairingScanner.tsx".',
      '    at viteLog (file:///node_modules/vite/dist/node/chunks/dep.js:1:1)',
    ].join('\n');
    expect(firstErrorLine(output)).toContain('Rollup failed to resolve import "jsqr"');
  });

  it('falls back to the cross line when there is no Rollup marker', () => {
    expect(firstErrorLine('building...\n✗ Build failed in 12ms\n')).toBe('✗ Build failed in 12ms');
  });

  it('survives a chunk boundary mid-line', () => {
    const truncated = 'ing for production...\ntransforming...\nerror during build:\nthe real error\n';
    expect(firstErrorLine(truncated)).toBe('the real error');
  });

  it('never answers with nothing', () => {
    expect(firstErrorLine('')).toBeTruthy();
    expect(firstErrorLine('\n\n  \n')).toBeTruthy();
    expect(firstErrorLine('some unrecognised tail')).toBe('some unrecognised tail');
  });
});

function measured(budget: typeof ENTRY_BUDGET, subject: string, bytes: number) {
  return budgetFromLine(budgetLine(budget, { subject, bytes }));
}

const overEntry = measured(ENTRY_BUDGET, 'assets/index-a.js', ENTRY_BUDGET.kb * 1000 + 230);
const withinEntry = measured(ENTRY_BUDGET, 'assets/index-a.js', ENTRY_BUDGET.kb * 800);
const overFirstPaint = measured(FIRST_PAINT_BUDGET, '(2 chunks: a.js, b.js)', FIRST_PAINT_BUDGET.kb * 1000 + 12_340);
const withinFirstPaint = measured(FIRST_PAINT_BUDGET, '(2 chunks: a.js, b.js)', FIRST_PAINT_BUDGET.kb * 800);

describe('the status record', () => {
  const at = '2026-08-21T12:00:00.000Z';

  it('carries the error only when the build failed', () => {
    expect(buildStatusRecord({ ok: true, at, error: 'stale', stage: 'build', buildId: 'b-1' })).toEqual({
      ok: true,
      at,
      error: null,
      stage: null,
      build_id: 'b-1',
      chunkBudgets: {},
    });
  });

  it('records the first build with the watcher pid and the failed stage', () => {
    expect(firstBuildRecord({ pid: 42, ok: false, at, stage: 'install', buildId: null })).toEqual({
      pid: 42,
      ok: false,
      at,
      stage: 'install',
      build_id: null,
    });
    expect(firstBuildRecord({ pid: 42, ok: true, at, stage: 'build', buildId: 'b-1' }).stage).toBeNull();
  });

  it('keeps a served build green while recording each budget overrun', () => {
    const chunkBudgets = { entry: overEntry, 'first-paint': overFirstPaint };
    const record = buildStatusRecord({ ok: true, at, chunkBudgets });
    expect(record.ok).toBe(true);
    expect(record.chunkBudgets).toEqual(chunkBudgets);
  });

  it('names the install as the failed stage when npm ci failed', () => {
    const record = buildStatusRecord({ ok: false, at, error: 'npm ci failed (exit 1)', stage: 'install' });
    expect(record.ok).toBe(false);
    expect(record.error).toContain('npm ci failed');
    expect(record.stage).toBe('install');
  });

  it('defaults a failure with no stage to the build', () => {
    expect(buildStatusRecord({ ok: false, at, error: 'Rollup failed' }).stage).toBe('build');
  });

  it('normalises a missing error to null rather than undefined', () => {
    const record = buildStatusRecord({ ok: false, at });
    expect(record.error).toBeNull();
    expect(JSON.parse(JSON.stringify(record))).toHaveProperty('error');
  });
});

describe('the vite build child', () => {
  it('is told it runs under the watcher, bound to the watcher\'s own pid', () => {
    const env = buildChildEnv({ PATH: '/usr/bin' }, 4242, 'b-7');
    expect(env[WATCHER_ENV]).toBe('4242');
    expect(env[BUILD_ID_ENV]).toBe('b-7');
    expect(env.LUCIDOS_ATOMIC_DIST).toBe('1');
    expect(env.PATH).toBe('/usr/bin');
    expect(underDevBuildWatch(env, 4242)).toBe(true);
  });

  it('overrides a stale value inherited from whatever started the watcher', () => {
    expect(buildChildEnv({ [WATCHER_ENV]: '1' }, 4242)[WATCHER_ENV]).toBe('4242');
  });

  it('counts a build as green only when dist/ carries its own build id', () => {
    expect(publishOutcome(true, 'b-2', 'b-2')).toBe('ok');
    expect(publishOutcome(true, 'b-2', 'b-1')).toBe('unpublished');
    expect(publishOutcome(true, 'b-2', null)).toBe('unpublished');
    expect(publishOutcome(false, 'b-2', 'b-2')).toBe('failed');
  });

  it('shares its two names with the budget plugin', () => {
    expect(WATCHER_ENV).toBe(DEV_BUILD_WATCH_ENV);
    expect(WATCHER_PREFIX).toBe(BUDGET_LINE_PREFIX);
  });
});

describe('reading a budget measurement', () => {
  it('parses the line the budget plugin prints', () => {
    expect(overEntry).toEqual({
      budget: ENTRY_BUDGET.name,
      label: ENTRY_BUDGET.label,
      subject: 'assets/index-a.js',
      bytes: ENTRY_BUDGET.kb * 1000 + 230,
      budgetBytes: ENTRY_BUDGET.kb * 1000,
      overBudget: true,
    });
    expect(withinEntry?.overBudget).toBe(false);
    expect(overFirstPaint?.budget).toBe(FIRST_PAINT_BUDGET.name);
  });

  it('ignores every other line, and a malformed measurement', () => {
    expect(budgetFromLine('dist/assets/index-a.js  600.23 kB')).toBeNull();
    expect(budgetFromLine(`${WATCHER_PREFIX}{not json`)).toBeNull();
    expect(budgetFromLine(`${WATCHER_PREFIX}{"subject":"a.js","bytes":1,"budgetBytes":2}`)).toBeNull();
  });

  it('names the budget, the size and the limit in the overrun alert', () => {
    const alert = budgetAlert('broken', overFirstPaint);
    expect(alert.title).toBe('First-paint set is over its budget');
    expect(alert.message).toContain(`${FIRST_PAINT_BUDGET.kb + 12.34} kB`);
    expect(alert.message).toContain(`${FIRST_PAINT_BUDGET.kb}.00 kB`);
    expect(alert.message).toContain('(2 chunks: a.js, b.js)');
    expect(budgetAlert('recovered', withinEntry).title).toBe('Entry chunk is back within its budget');
  });
});

describe('announcing a budget edge', () => {
  it('stays quiet on a first build within every budget', () => {
    const { alerts } = budgetAlerts({}, { entry: withinEntry, 'first-paint': withinFirstPaint });
    expect(alerts).toEqual([]);
  });

  it('speaks once for the budget that crossed, and only that one', () => {
    const first = budgetAlerts({}, { entry: withinEntry, 'first-paint': withinFirstPaint });
    const second = budgetAlerts(first.within, { entry: withinEntry, 'first-paint': overFirstPaint });
    expect(second.alerts.map((a: { title: string }) => a.title)).toEqual(['First-paint set is over its budget']);
    const third = budgetAlerts(second.within, { entry: withinEntry, 'first-paint': overFirstPaint });
    expect(third.alerts).toEqual([]);
    const fourth = budgetAlerts(third.within, { entry: withinEntry, 'first-paint': withinFirstPaint });
    expect(fourth.alerts.map((a: { title: string }) => a.title)).toEqual(['First-paint set is back within its budget']);
  });

  it('keeps the last state of a budget a build did not measure', () => {
    const over = budgetAlerts({}, { entry: overEntry });
    const silent = budgetAlerts(over.within, {});
    expect(silent.alerts).toEqual([]);
    expect(silent.within).toEqual(over.within);
  });
});

describe('a watch whose file-system events stopped', () => {
  const base = { built: 'tree-a', current: 'tree-b', eventSinceBuild: false };

  it('re-arms and builds when the committed inputs moved and no event said so', () => {
    expect(pollAction(base)).toBe('rearm-and-build');
  });

  it('builds nothing while the committed inputs are unchanged', () => {
    expect(pollAction({ ...base, current: 'tree-a' })).toBe('none');
  });

  it('builds nothing twice for a change an event already caught', () => {
    expect(pollAction({ ...base, eventSinceBuild: true })).toBe('none');
  });

  it('treats a probe that could not run as unknown, never as a change', () => {
    expect(pollAction({ ...base, current: null })).toBe('none');
    expect(pollAction({ ...base, built: null })).toBe('none');
  });
});

describe('the committed inputs the poll asks git about', () => {
  it('are exactly the watched inputs, relative to the project root', () => {
    const absolute = [...watchDirs, ...watchFiles];
    const paths = gitInputPaths(PROJECT_DIR, absolute);
    expect(paths).toHaveLength(absolute.length);
    for (const [i, path] of paths.entries()) {
      expect(path.startsWith('/')).toBe(false);
      expect(path.startsWith('..')).toBe(false);
      expect(absolute[i].endsWith(path)).toBe(true);
    }
    expect(paths).toContain('crates/lucidos-app/src');
    expect(paths).toContain('package-lock.json');
    expect(paths).toContain('packages/lucidos-sdk/src');
  });
});

describe('watcher recovery', () => {
  it('resets a failed build, records the error, and drains queued work', () => {
    const calls: string[] = [];
    handleBuildSpawnError(new Error('EAGAIN'), '42-1-7', {
      reset: () => calls.push('reset'),
      record: (ok: boolean, error: string, stage: string, _budgets: object, buildId: string) =>
        calls.push(`${ok}: ${error} (${stage}, ${buildId})`),
      drain: () => calls.push('drain'),
    });
    expect(calls).toEqual(['reset', 'false: could not start vite build: EAGAIN (build, 42-1-7)', 'drain']);
  });

  it('reads a child killed by a signal as killed, never as a failed build', () => {
    expect(buildChildOutcome(null, 'SIGTERM')).toBe('killed');
    expect(buildChildOutcome(0, null)).toBe('ok');
    expect(buildChildOutcome(1, null)).toBe('failed');
  });

  it('retries the first failed install or killed build, and reports the second in a row', () => {
    expect(repeatedFailureAction(1)).toBe('retry');
    expect(repeatedFailureAction(2)).toBe('report');
  });
});

describe('the watcher signal policy', () => {
  it('ignores SIGTERM and stops on SIGUSR2, SIGINT and SIGHUP', () => {
    expect(IGNORED_SIGNALS).toEqual(['SIGTERM']);
    expect(STOP_SIGNALS).toEqual(['SIGUSR2', 'SIGINT', 'SIGHUP']);
  });

  it('never lists one signal as both ignored and a stop', () => {
    expect(STOP_SIGNALS.filter((s: string) => IGNORED_SIGNALS.includes(s))).toEqual([]);
  });

  it('leaves SIGUSR1 to the Node inspector', () => {
    expect([...IGNORED_SIGNALS, ...STOP_SIGNALS]).not.toContain('SIGUSR1');
  });

  it('closes failed watches and schedules a build before the poll retries them', () => {
    const stop = vi.fn();
    const schedule = vi.fn();
    handleWatchError(new Error('watch lost'), { stop, schedule });
    expect(stop).toHaveBeenCalledBefore(schedule);
  });
});

describe('the watch in a source store', () => {
  const settled = { built: 'one', current: 'one', building: false, lastOk: true, currentHasFolder: true };

  it('builds each new target once', () => {
    expect(storePollAction({ ...settled, built: null })).toBe('build');
    expect(storePollAction({ ...settled, current: 'two', currentHasFolder: false })).toBe('build');
    expect(storePollAction(settled)).toBe('none');
  });

  it('waits while a build runs or the target is unreadable', () => {
    expect(storePollAction({ ...settled, current: 'two', building: true })).toBe('none');
    expect(storePollAction({ ...settled, current: null })).toBe('none');
  });

  it('repeats a failed target only after another process built it', () => {
    const failed = { ...settled, lastOk: false };
    expect(storePollAction({ ...failed, currentHasFolder: false })).toBe('none');
    expect(storePollAction(failed)).toBe('build');
  });

  it('reports the recorded failure of its own build, and else the first error line', () => {
    const record = { build_id: 'one', state: 'failed', error: 'npm ci failed', stage: 'install' };
    expect(storeFailure(record, 'one', '')).toEqual({ error: 'npm ci failed', stage: 'install' });
    const tail = 'error: broken import';
    const own = { error: firstErrorLine(tail), stage: 'build' };
    expect(storeFailure(record, 'two', tail)).toEqual(own);
    expect(storeFailure({ ...record, state: 'built' }, 'one', tail)).toEqual(own);
    expect(storeFailure(null, 'one', tail)).toEqual(own);
  });

  it('knows its store only from the frontend tree of a finished one', () => {
    const store = mkdtempSync(join(tmpdir(), 'lucidos-store-'));
    try {
      const frontend = join(store, 'frontend');
      mkdirSync(frontend);
      expect(sourceStoreOf(frontend)).toBeNull();
      writeFileSync(join(store, 'trusted.json'), '{}');
      expect(sourceStoreOf(frontend)).toBe(store);
      expect(sourceStoreOf(join(store, 'tree'))).toBeNull();
    } finally {
      rmSync(store, { recursive: true });
    }
  });
});
