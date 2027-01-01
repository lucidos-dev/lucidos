import assert from 'node:assert/strict';
import { test } from 'node:test';
import { deriveChanges } from './stage-rules.mjs';
import { LUCIDOS_STAGE_MAP } from './lucidos-stage-map.mjs';
import { engineBuildBreakdown, engineChangeBreakdown, ENGINE_BUILD_LABEL, FRESH_ENGINE_BUILD_LABEL, TOO_FEW_BELOW } from './unit-costs.mjs';

const BASE = Date.parse('2026-11-02T12:00:00Z');
const at = (ms) => new Date(BASE + ms).toISOString();
const window = { since: BASE, now: BASE + 200_000 };
const event = (type, ms, data, seq = ms, thread = null) => ({ seq, at: at(ms), thread, type, data });
const build = (end, duration_ms = 10_000, outcome = 'succeeded', built_head) =>
  event('EngineBuildCompleted', end, { duration_ms, outcome, built_head });
const lease = (end, request_id, { wait_ms = 1000, hold_ms = 4000, profile = 'debug' } = {}) =>
  event('BuildSlotReleased', end, { label: `${ENGINE_BUILD_LABEL} (${profile})`, request_id, wait_ms, hold_ms });
const step = (end, request_id, duration_ms = 2000, label = ENGINE_BUILD_LABEL, outcome = 'succeeded') =>
  event('BuildSlotStepCompleted', end, { request_id, duration_ms, label, outcome });

for (const [name, attempts, input, expected] of [
  ['single lease', 1, (s) => [lease(s + 6000, s), step(s + 4000, s)], [1000, 2000, 2000, 0, 5000]],
  ['retry and the gap before it', 2, (s) => [lease(s + 6000, s), step(s + 4000, s), lease(s + 9500, s + 1, { hold_ms: 2000 })], [1000, 2000, 2000, 3500, 1500]],
  ['clean and profiled cargo', 1, (s) => [lease(s + 6000, s, { profile: 'local-release' }), step(s + 3000, s, 1000, FRESH_ENGINE_BUILD_LABEL), step(s + 5000, s, 2000, `${ENGINE_BUILD_LABEL} (local-release)`), step(s + 5000, s + 1), step(s + 6000, s, 600, 'dev window build')], [1000, 3000, 1000, 0, 5000]],
]) {
  test(`build parts conserve time: ${name}`, () => {
    const events = Array.from({ length: TOO_FEW_BELOW }, (_, i) => {
      const s = i * 20_000;
      return [...input(s), build(s + 10_000)];
    }).flat().reverse();
    const { by_outcome } = engineBuildBreakdown(events, window);
    const { parts, coverage } = by_outcome.succeeded;
    assert.deepEqual(coverage, { total: TOO_FEW_BELOW, joined: TOO_FEW_BELOW, missing: {}, attempts: { [attempts]: TOO_FEW_BELOW } });
    const actual = ['slot_wait', 'compile', 'in_slot_rest', 'retry', 'outside_slot'].map((name) => parts[name].p50);
    assert.deepEqual(actual, expected);
    assert.equal(actual.reduce((a, b) => a + b), parts.duration.p50);
    assert.ok(actual.every((ms) => ms >= 0));
  });
}

for (const [name, extra, reason, hasLease] of [
  ['no release', [], 'no-lease', false],
  ['overlapping leases', [lease(6000, 1), lease(7000, 2)], 'ambiguous', false],
  ['overlapping builds even when a lease fits just one', [lease(6000, 1), build(12_000, 4000, 'failed')], 'ambiguous', false],
  ['missing request id', [lease(6000), step(4000)], 'no-step', true],
  ['missing cargo step', [lease(6000, 1)], 'no-step', true],
  ['cargo exceeds the hold', [lease(6000, 1), step(4000, 1, 5000)], 'no-step', true],
  ['tolerance cannot make a negative residual', [lease(10_200, 1, { wait_ms: 1000, hold_ms: 9500 })], 'ambiguous', false],
]) {
  test(`build coverage does not fabricate samples: ${name}`, () => {
    const { coverage, parts } = engineBuildBreakdown([build(10_000), ...extra], window).by_outcome.succeeded;
    assert.deepEqual(coverage, { total: 1, joined: 0, missing: { [reason]: 1 }, attempts: hasLease ? { 1: 1 } : {} });
    assert.equal(parts.duration.n, 1);
    assert.equal(parts.slot_wait.n, Number(hasLease));
    assert.equal(parts.hold.n, Number(hasLease));
    assert.equal(parts.compile.n, 0);
    assert.equal(parts.in_slot_rest.n, 0);
  });
}

const landing = (ms, change_id, post_merge_sha, { content = 'code', requires_restart = true, repo_root = '/example/repo', ...rest } = {}) => [
  event('ChangeApplyRequested', ms - 1, { repo_root, change_id }, ms - 1, change_id),
  event('ChangeApplied', ms, { change_id, content, requires_restart, post_merge_sha, ...rest }, ms, change_id),
];
const measureChanges = (events) => engineChangeBreakdown(
  deriveChanges(events, { map: LUCIDOS_STAGE_MAP, observedAt: window.now }), events, window,
);

test('three engine changes can share one build, with queue overlap counted once', () => {
  const covering = build(40_000, 10_000, 'succeeded', 'cccccccc');
  const events = [
    ...landing(5000, 'a', 'aaaaaaaa'),
    ...landing(15_000, 'b', 'bbbbbbbb'),
    ...landing(35_000, 'c', undefined, { landing_merge_sha: 'cccccccc' }),
    build(20_000, 20_000, 'failed'), build(25_000, 10_000, 'failed'),
    build(28_000, 3000, 'skipped-locked'), covering,
  ];
  const { coverage, parts, records } = measureChanges(events.reverse());
  assert.deepEqual(coverage, {
    total: 3, covered: 3, missing: {}, sole: 0, shared: 3,
    timing: { 'started-after-landing': 2, 'joined-in-flight': 1 },
  });
  assert.equal(engineBuildBreakdown(events, window).by_outcome.succeeded.coverage.total, 1);
  assert.equal(parts.build_time.n, 3);
  assert.deepEqual(records.map(({ queue, behind_build, start_delay, build_time, sharing, build_seq }) =>
    [queue, behind_build, start_delay, build_time, sharing, build_seq]), [
    [25_000, 20_000, 5000, 10_000, 3, covering.seq],
    [15_000, 10_000, 5000, 10_000, 3, covering.seq],
    [0, 0, 0, 5000, 3, covering.seq],
  ]);
});

test('only eligible engine landings count, and missing timing is not sampled', () => {
  const events = [
    ...landing(5000, 'covered', 'aaaaaaaa'),
    ...landing(6000, 'no-sha', 'invalid'),
    ...landing(7000, 'wrong-repo', 'bbbbbbbb', { repo_root: '/example/other' }),
    ...landing(8000, 'plan', 'cccccccc', { content: 'plan-only' }),
    ...landing(9000, 'frontend', 'dddddddd', { requires_restart: false }),
    build(10_000, 2000, 'failed', 'aaaaaaaa'),
    build(12_000, 1000, 'succeeded', 'aaaaaaaa'),
    build(13_000, 1000, 'succeeded', 'aaaaaaaa'),
    build(200_001, 1000, 'succeeded', 'bbbbbbbb'),
  ];
  const { coverage, parts, records } = measureChanges(events);
  assert.deepEqual(coverage, {
    total: 3, covered: 1, missing: { 'no-landing-sha': 1, 'no-covering-build': 1 },
    sole: 1, shared: 0, timing: { 'started-after-landing': 1 },
  });
  assert.equal(parts.queue.n, 1);
  assert.equal(records[0].build_seq, 12_000);
  for (const row of records.slice(1)) {
    assert.deepEqual([row.build_seq, row.queue, row.behind_build, row.start_delay, row.build_time, row.sharing], Array(6).fill(null));
  }
});

test('failed cargo time counts and skipped builds are counted without a split', () => {
  const events = [build(-1), build(10_000, 10_000, 'failed'), build(5000, 200, 'skipped-locked'),
    lease(6000, 1), step(4000, 1, 2000, ENGINE_BUILD_LABEL, 'failed'), build(200_001)];
  const { by_outcome, skipped_locked } = engineBuildBreakdown(events, window);
  assert.equal(skipped_locked, 1);
  assert.deepEqual(Object.keys(by_outcome), ['failed']);
  assert.equal(by_outcome.failed.coverage.joined, 1);
  assert.equal(by_outcome.failed.parts.compile.n, 1);
});

test('missing build duration reports no-build-duration instead of no-covering-build or no-lease', () => {
  const events = [
    ...landing(5000, 'missing-duration', 'aaaaaaaa'),
    event('EngineBuildCompleted', 12_000, { outcome: 'succeeded', built_head: 'aaaaaaaa' }),
  ];
  const { coverage: buildCoverage, parts: buildParts } = engineBuildBreakdown(events, window).by_outcome.succeeded;
  assert.deepEqual(buildCoverage, { total: 1, joined: 0, missing: { 'no-build-duration': 1 }, attempts: {} });
  assert.equal(buildParts.duration.n, 0);
  const { coverage: changeCoverage, records } = measureChanges(events);
  assert.deepEqual(changeCoverage, {
    total: 1, covered: 0, missing: { 'no-build-duration': 1 }, sole: 0, shared: 0, timing: {},
  });
  assert.equal(records[0].reason, 'no-build-duration');
});

test('a short lease at the tolerance boundary of two adjacent builds is ambiguous for both', () => {
  const events = [
    build(10_000, 10_000, 'succeeded'),
    build(20_000, 10_000, 'succeeded'),
    lease(10_200, 1, { wait_ms: 100, hold_ms: 300 }),
    step(10_100, 1, 100),
  ];
  const { coverage, parts } = engineBuildBreakdown(events, window).by_outcome.succeeded;
  assert.deepEqual(coverage, { total: 2, joined: 0, missing: { ambiguous: 2 }, attempts: {} });
  assert.equal(parts.slot_wait.n, 0);
});
