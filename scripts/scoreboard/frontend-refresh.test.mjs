import assert from 'node:assert/strict';
import { test } from 'node:test';
import { buildScoreboard } from './unit-costs.mjs';

const MIN = 60_000;
const epoch = Date.parse('2026-11-02T00:00:00Z');
const at = (minute) => new Date(epoch + minute * MIN).toISOString();
const event = (seq, type, data, thread = null, minute = seq) => ({ seq, at: at(minute), type, thread, data });
const commit = (digit) => digit.repeat(10);
const repo = '/work/example-repo';
const serve = (seq, digit) => event(seq, 'ServedFrontendCommitChanged', { source_commit: commit(digit) });
const activate = (seq, engine, frontend) => event(seq, 'EngineVersionActivated', {
  build_id: `${commit(engine)}-test`, frontend_source_commit: frontend == null ? null : commit(frontend),
});
const build = (seq, digit, duration_ms = MIN, outcome = 'succeeded') =>
  event(seq, 'EngineBuildCompleted', { built_head: commit(digit).repeat(4), outcome, duration_ms });

function land(seq, digit, { restart = false, root = repo } = {}) {
  return [
    event(seq - 2, 'PlanApproved', { kind: 'simple-fix' }, digit),
    event(seq - 1, 'ChangeApplyRequested', { change_id: digit, repo_root: root }, digit),
    event(seq, 'ChangeApplied', {
      change_id: digit, content: 'code', client_update: true, requires_restart: restart,
      landing_merge_sha: commit(digit).repeat(4),
    }, digit),
  ];
}

function measure(events) {
  const { frontend_refresh, frontend_refresh_breakdown } = buildScoreboard(events, { observedAt: at(100), days: 1 }).unit_costs;
  assert.equal(Object.values(frontend_refresh_breakdown.paths).reduce((n, path) => n + path.apply_to_live.n, 0), frontend_refresh.n);
  return frontend_refresh_breakdown;
}

const activation = 'EngineVersionActivated';
const served = 'ServedFrontendCommitChanged';

function intervals(record) {
  return Object.fromEntries(Object.entries(record.intervals_ms).map(([key, ms]) => [key, ms == null ? null : ms / MIN]));
}

test('paths count changes and distinct proof events independently', () => {
  const { paths, records } = measure([
    activate(1, '0', '0'), ...land(4, 'a'), ...land(7, 'b'), serve(8, 'b'),
    ...land(11, 'c', { restart: true }), ...land(14, 'd'), ...land(17, 'e'), ...land(20, 'f'),
    build(21, 'f'), build(22, 'c', MIN, 'failed'), build(23, 'c'), build(24, 'f'), build(25, 'c'),
    activate(26, 'c', 'f'), build(27, 'c'),
  ]);
  assert.deepEqual(paths[served], {
    apply_to_live: { n: 2, tooFew: true }, proof_events: 1, largest_shared_group: 2, unknown: {},
  });
  assert.equal(paths[activation].apply_to_live.n, 3);
  assert.equal(paths[activation].proof_events, 1);
  assert.equal(paths[activation].largest_shared_group, 3);
  const activated = records.filter((r) => r.proof.type === activation);
  assert.deepEqual(activated.map((r) => r.proof.seq), [26, 26, 26]);
  assert.ok(activated.every((r) => r.engine_change_pending_at_apply && r.successful_builds_between === 2));
  assert.deepEqual(intervals(activated[0]), {
    apply_to_covering_build: 7, covering_to_activated_build: 4, after_activated_build: 1,
  });
});

test('the same build gives a measured zero between completions', () => {
  const { records: [record], activation: details } = measure([
    activate(1, '0', '0'), ...land(4, 'a'), build(5, 'a'), activate(6, 'a', 'a'),
  ]);
  assert.deepEqual(intervals(record), {
    apply_to_covering_build: 1, covering_to_activated_build: 0, after_activated_build: 1,
  });
  assert.equal(record.successful_builds_between, 0);
  assert.equal(details.intervals.covering_to_activated_build.n, 1);
  assert.equal(details.engine_change_pending_at_apply, 0);
});

test('missing builds, missing durations and pre-Apply builds do not yield invented intervals', () => {
  const cases = [
    [[build(2, 'c')], 'c', ['no-covering-build', 'activated-build-before-apply'], [null, null, null]],
    [[build(5, 'c')], 'c', ['no-covering-build'], [null, null, 3]],
    [[build(5, 'a')], 'c', ['no-activated-build'], [1, null, null]],
    [[build(5, 'a', null), build(6, 'c')], 'c', ['no-build-duration'], [null, null, 2]],
    [[build(5, 'a'), build(6, 'c', null)], 'c', ['no-build-duration'], [1, null, null]],
    [[build(2, 'c'), build(5, 'a')], 'c', ['activated-build-before-apply'], [null, null, null]],
    [[build(5, 'c'), build(6, 'a')], 'c', ['activated-build-before-covering-build'], [2, null, 3]],
  ];
  for (const [builds, running, reasons, expected] of cases) {
    const { paths, records: [record], activation: details } = measure([
      activate(1, '0', '0'), ...land(4, 'a'), ...builds, activate(8, running, 'a'),
    ]);
    assert.equal(record.apply_to_live_ms, 4 * MIN);
    assert.deepEqual(record.reasons, reasons);
    assert.deepEqual(paths[activation].unknown, Object.fromEntries(reasons.map((reason) => [reason, 1])));
    assert.deepEqual(Object.values(intervals(record)), expected);
    assert.deepEqual(Object.values(details.intervals).map(({ n }) => n), expected.map((ms) => Number(ms != null)));
  }
});

test('pending evidence uses earlier, same-repository engine landings and their proof', () => {
  const { records, activation: details } = measure([
    activate(1, '0', '0'), ...land(4, 'a', { restart: true }), activate(5, 'a', '0'),
    ...land(8, 'b', { restart: true, root: '/work/other-repo' }),
    ...land(11, 'c'), ...land(14, 'd', { restart: true }), activate(15, 'a', 'c'),
    ...land(18, 'e'), activate(19, 'a', 'e'),
  ]);
  assert.deepEqual(records.map((r) => r.engine_change_pending_at_apply), [false, true]);
  assert.equal(details.engine_change_pending_at_apply, 1);
});

test('pending evidence ignores engine changes reverted before Apply and keeps those reverted after', () => {
  const { records } = measure([
    activate(1, '0', '0'),
    ...land(4, 'a', { restart: true }),
    event(5, 'ChangeReverted', { change_id: 'a' }, 'a'),
    ...land(8, 'b'),
    activate(9, '0', 'b'),
    ...land(12, 'c', { restart: true }),
    ...land(15, 'd'),
    event(16, 'ChangeReverted', { change_id: 'c' }, 'c'),
    activate(17, '0', 'd'),
  ]);
  assert.deepEqual(records.map((r) => r.engine_change_pending_at_apply), [false, true]);
});

test('activation proof and build lookup share the same observation stream', () => {
  const events = [
    activate(1, '0', '0'),
    ...land(4, 'a'),
    build(105, 'a'),
    activate(106, 'a', 'a'),
  ];
  const { records: [record] } = measure(events);
  assert.deepEqual(record.reasons, []);
  assert.deepEqual(intervals(record), {
    apply_to_covering_build: 101,
    covering_to_activated_build: 0,
    after_activated_build: 1,
  });
});

test('unproven and not-yet-live changes have reasons but belong to neither path', () => {
  const missingBaseline = measure([...land(4, 'a'), serve(5, 'a')]);
  const unresolved = measure([serve(1, '0'), ...land(4, 'a'), activate(5, '0'), serve(6, 'a')]);
  const reverted = measure([
    serve(1, '0'), ...land(4, 'a'), event(5, 'ChangeReverted', { change_id: 'a' }, 'a'), serve(6, 'a'),
  ]);
  for (const result of [missingBaseline, unresolved, reverted]) {
    assert.deepEqual(result.unknown, { 'live-unproven': 1 });
    assert.equal(result.records[0].proof, null);
  }
  assert.deepEqual(measure([serve(1, '0'), ...land(4, 'a')]).unknown, { 'not-live': 1 });
});
