import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { buildScoreboard, crateGraph, ENGINE_BUILD_LABEL, FRESH_ENGINE_BUILD_LABEL, isEngineBuildLeaseLabel, laneWaitBreakdown, readyToLandBreakdown, summarize, suiteTimings, TOO_FEW_BELOW } from './unit-costs.mjs';

const MIN = 60_000;

function load(name) {
  return JSON.parse(readFileSync(new URL(`./fixtures/${name}.json`, import.meta.url), 'utf8'));
}

test('the worked example keeps its rollout and lead time', () => {
  const { events, observed_at } = load('worked-example');
  const { lead_time, stages, coverage, changes } = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  const golden = JSON.parse(readFileSync(new URL('./worked-example-rollout.golden.json', import.meta.url), 'utf8'));
  assert.deepEqual({ lead_time, stages, coverage, changes }, golden);
});

function fixtureBoard(name, selectEvents = (events) => events) {
  const { events, observed_at } = load(name);
  return buildScoreboard(selectEvents(events), { observedAt: observed_at, days: 7 });
}

test('the existing stage, lead time, wait and change rows stay stable', () => {
  const golden = JSON.parse(readFileSync(new URL('./ready-to-land-baseline.golden.json', import.meta.url), 'utf8'));
  for (const [name, expected] of Object.entries(golden)) {
    const { stages, lead_time, waits, changes } = fixtureBoard(name);
    assert.deepEqual({ stages, lead_time, waits, changes }, expected, name);
  }
});

test('frontend refresh paths account for every measured change in the fixtures', () => {
  for (const file of readdirSync(new URL('./fixtures/', import.meta.url))) {
    const { unit_costs: { frontend_refresh, frontend_refresh_breakdown } } = fixtureBoard(file.replace(/\.json$/, ''));
    const pathSamples = Object.values(frontend_refresh_breakdown.paths).map((path) => path.apply_to_live.n);
    assert.equal(pathSamples.reduce((sum, n) => sum + n, 0), frontend_refresh.n, file);
  }
});

test('ready-to-land coverage matches the stage table and closed parts sum on every fixture', () => {
  for (const file of readdirSync(new URL('./fixtures/', import.meta.url))) {
    const { stages, unit_costs } = fixtureBoard(file.replace(/\.json$/, ''));
    const { coverage, parts, records } = unit_costs.ready_to_land_breakdown;
    const stage = stages['ready-to-land'];
    assert.equal(coverage.closed, stage?.visits.n ?? 0, file);
    assert.equal(coverage.open, stage?.open ?? 0, file);
    assert.equal(coverage.unknown, stage?.unknown ?? 0, file);
    const missing = Object.values(coverage.missing).reduce((sum, n) => sum + n, 0);
    assert.equal(coverage.visits, coverage.closed + coverage.open + coverage.unknown + missing, file);
    assert.equal(records.length, coverage.visits, file);
    for (const key of ['visit', 'apply_wait', 'rest']) assert.equal(parts[key].n, coverage.closed, file);
    assert.equal(parts.apply_wait_when_recorded.n, coverage.with_apply_wait, file);
    for (const record of records.filter((r) => r.state === 'closed')) {
      assert.ok(record.apply_wait_ms >= 0 && record.rest_ms >= 0, file);
      assert.equal(record.apply_wait_ms + record.rest_ms, record.visit_ms, file);
    }
  }
});

test('standing Apply at entry is recorded without inventing a wait', () => {
  const { coverage, records: [visit] } = fixtureBoard('overlapping-waits').unit_costs.ready_to_land_breakdown;
  assert.equal(coverage.standing_apply_at_entry, 1);
  assert.equal(coverage.no_apply_wait_other, 0);
  assert.equal(visit.standing_apply_at_entry, true);
  assert.equal(visit.apply_wait_ms, 0);
});

test('standing Apply at entry does not hide the wait after it is dropped', () => {
  const board = fixtureBoard('apply-failed-return', ([proposal, ...rest]) => [
    { seq: 0, at: '2026-11-02T09:59:00Z', type: 'StandingApplyArmed', thread: proposal.thread, data: {} },
    proposal,
    { seq: 1.5, at: '2026-11-02T10:04:00Z', type: 'StandingApplyDropped', thread: proposal.thread, data: {} },
    ...rest,
  ]);
  const { coverage, records: [visit] } = board.unit_costs.ready_to_land_breakdown;
  assert.equal(coverage.standing_apply_at_entry, 1);
  assert.equal(coverage.with_apply_wait, 2);
  assert.equal(visit.standing_apply_at_entry, true);
  assert.equal(visit.apply_wait_ms, 6 * MIN);
});

test('a same-timestamp Apply without standing Apply is a closed visit with no elapsed wait', () => {
  const { coverage } = fixtureBoard('overlapping-waits', (events) => events.filter((e) => e.type !== 'StandingApplyArmed')).unit_costs.ready_to_land_breakdown;
  assert.equal(coverage.closed, 1);
  assert.equal(coverage.standing_apply_at_entry, 0);
  assert.equal(coverage.no_apply_wait_other, 1);
});

test('rework and failed Apply keep each ready-to-land visit separate', () => {
  for (const name of ['rework-after-proposal', 'apply-failed-return']) {
    const { coverage, records } = fixtureBoard(name).unit_costs.ready_to_land_breakdown;
    assert.equal(coverage.changes, 1, name);
    assert.equal(coverage.repeat_visits, 1, name);
    assert.equal(coverage.changes_with_repeats, 1, name);
    assert.deepEqual(records.map((v) => v.index), [0, 1], name);
    assert.deepEqual(records.map((v) => v.apply_wait_ms / MIN), [10, 5], name);
    assert.deepEqual(records.map((v) => v.rest_ms / MIN), name === 'apply-failed-return' ? [0, 5] : [80, 0], name);
  }
});

test('open, discarded and superseded visits stay out of the percentiles', () => {
  const board = fixtureBoard('discarded-ready-to-land', ([proposal, discarded]) => [
    { ...proposal, seq: 0, data: { ...proposal.data, change_id: 'superseded' } },
    proposal,
    discarded,
    { ...proposal, seq: 3, thread: 'thread-b' },
  ]);
  const { coverage, parts, records } = board.unit_costs.ready_to_land_breakdown;
  assert.equal(coverage.visits, 3);
  assert.equal(coverage.open, 1);
  assert.deepEqual(coverage.missing, { discarded: 1, superseded: 1 });
  assert.equal(parts.visit.n, 0);
  assert.deepEqual(records.map((v) => v.state), ['missing', 'missing', 'open']);
  assert.deepEqual(records.map((v) => v.visit_ms), [null, null, null]);
});

test('Apply intervals are clipped to the visit and overlaps count once', () => {
  const { coverage, records: [closed, unknown] } = readyToLandBreakdown([{ change: {
    thread: 'thread-a',
    changeId: 'change-a',
    visits: [
      { stage: 'ready-to-land', start: 10, end: 30 },
      { stage: 'ready-to-land', start: 40, end: null, endUnknown: true },
    ],
    conditions: [
      { kind: 'apply', start: 5, end: 17 },
      { kind: 'apply', start: 15, end: 20 },
      { kind: 'apply', start: 25, end: 35 },
      { kind: 'apply', start: 1, end: 2 },
      { kind: 'question', start: 10, end: 30 },
    ],
  } }]);
  assert.equal(coverage.clipped, 2);
  assert.equal(coverage.unknown, 1);
  assert.equal(coverage.closed, 1);
  assert.equal(closed.apply_wait_ms, 15);
  assert.equal(closed.rest_ms, 5);
  assert.equal(unknown.state, 'unknown');
});

test('engine build labels match the shell emitter', () => {
  const shell = readFileSync(new URL('../lib/workspace.sh', import.meta.url), 'utf8');
  const lease = shell.match(/^\s*label="([^"]+\(\$profile\))"$/m)?.[1];
  assert.equal(lease, `${ENGINE_BUILD_LABEL} ($profile)`);
  assert.ok(isEngineBuildLeaseLabel(lease.replace('$profile', 'local-release')));
  assert.ok(shell.includes(`cargo_build_in_slot "${ENGINE_BUILD_LABEL}"`));
  assert.ok(shell.includes('cargo_in_slot "$label ($profile)" build'));
  assert.ok(shell.includes(`cargo_in_slot "${FRESH_ENGINE_BUILD_LABEL}"`));
});

const METADATA = {
  workspace_root: '/work/example-repo',
  packages: [
    { name: 'example-core', manifest_path: '/work/example-repo/crates/example-core/Cargo.toml', dependencies: [{ name: 'serde' }] },
    {
      name: 'example-app',
      manifest_path: '/work/example-repo/crates/example-app/Cargo.toml',
      dependencies: [{ name: 'example-core', path: '/work/example-repo/crates/example-core' }],
    },
  ],
};

test(`an aggregate over fewer than ${TOO_FEW_BELOW} values shows too few, with its count`, () => {
  assert.deepEqual(summarize([3]), { n: 1, tooFew: true });
  assert.deepEqual(summarize([]), { n: 0, tooFew: true });
  assert.deepEqual(summarize([1, 2, 3, 4, 5]), { n: 5, p50: 3, p90: 4.6 });
});

test('a class with one change shows too few, never a median', () => {
  const { events, observed_at } = load('worked-example');
  const board = buildScoreboard(events, { observedAt: observed_at, days: 7, crates: crateGraph(METADATA) });
  assert.deepEqual(board.classes.kind.feat, {
    changes: 1,
    lead_time: { n: 1, tooFew: true },
    rounds: { n: 1, tooFew: true },
  });
  assert.deepEqual(board.lead_time, { n: 1, tooFew: true });
  assert.deepEqual(board.coverage, { changes: 1, lead_time_known: 1, lead_time_unknown: {} });
  const [row] = board.changes;
  assert.equal(row.lead_time_ms, 100 * MIN);
  assert.equal(row.hardening_ms, 45 * MIN);
  assert.equal(row.rounds, 1);
});

test('the seven class attributes come from the change evidence', () => {
  const { events, observed_at } = load('worked-example');
  const extra = [
    { seq: 0.1, at: '2026-11-02T08:59:00Z', type: 'MessageReceived', thread: 'thread-a', data: { mode: 'human' } },
    { seq: 0.2, at: '2026-11-02T08:59:00Z', type: 'CodingAgentSettingsChanged', thread: 'thread-a', data: { coding_agent: 'claude-code', model: 'example-model', reasoning_effort: 'high' } },
    { seq: 7.5, at: '2026-11-02T10:46:00Z', type: 'HandoffCheckpointReached', thread: 'thread-a', data: { name: 'phase-commit', progress: { done: 2, total: 3 } } },
  ];
  const board = buildScoreboard([...extra, ...events], { observedAt: observed_at, days: 7, crates: crateGraph(METADATA) });
  assert.deepEqual(board.changes[0].classes, {
    plan_path: 'implementation plan',
    phases: '3',
    engine_or_frontend: 'engine',
    deepest_crate: 'example-core',
    kind: 'feat',
    agent: 'claude-code example-model high',
    started_by: 'human',
  });
});

test('a keep-alive turn with no model keeps the agent class whole', () => {
  const { events, observed_at } = load('worked-example');
  const settings = [
    { seq: 0.1, at: '2026-11-02T08:59:00Z', type: 'CodingAgentSettingsChanged', thread: 'thread-a', data: { coding_agent: 'claude-code', model: 'example-model', reasoning_effort: 'high' } },
    { seq: 7.5, at: '2026-11-02T10:46:00Z', type: 'CodingAgentSettingsChanged', thread: 'thread-a', data: { coding_agent: 'claude-code' } },
  ];
  const board = buildScoreboard([...settings, ...events], { observedAt: observed_at, days: 7 });
  assert.equal(board.changes[0].classes.agent, 'claude-code example-model high');
});

test('a later revert does not give a change the next change agent', () => {
  const { events, observed_at } = load('two-changes');
  const setting = (seq, model) => ({ seq, at: '2026-11-02T09:00:00Z', type: 'CodingAgentSettingsChanged', thread: 'thread-a', data: { coding_agent: 'claude-code', model } });
  const board = buildScoreboard([setting(0.5, 'model-one'), setting(6.5, 'model-two'), ...events], { observedAt: observed_at, days: 7 });
  assert.deepEqual(board.changes.map((r) => r.classes.agent), ['claude-code model-one', 'claude-code model-two']);
});

test('a plan-only Apply adds no zero to the rounds of its class', () => {
  const { events, observed_at } = load('plan-only-apply');
  const board = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  assert.deepEqual(board.classes.plan_path['implementation plan'].rounds, { n: 0, tooFew: true });
});

test('a missing crate graph or file list is unknown, never a guess', () => {
  const { events, observed_at } = load('no-plan-fact');
  const board = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  const classes = board.changes[0].classes;
  assert.equal(classes.deepest_crate, 'unknown');
  assert.equal(classes.plan_path, 'none');
  assert.equal(classes.kind, 'fix');
  assert.equal(classes.agent, 'unknown');
});

test('rounds per change count each round once, failed phases by name', () => {
  for (const name of ['harden-fails-and-returns', 'handoff-reemit']) {
    const { events, observed_at } = load(name);
    const board = buildScoreboard(events, { observedAt: observed_at, days: 7 });
    assert.equal(board.changes[0].rounds, 2, name);
  }
  const { events, observed_at } = load('handoff-reemit');
  const board = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  assert.deepEqual(board.unit_costs.failed_phases, { '4.5 lint-rust': 1 });
  assert.deepEqual(board.unit_costs.round_seconds, { n: 2, tooFew: true, without_start: 0 });
});

test('build slot holds group by label, and a release without timings is unrecorded', () => {
  const at = '2026-11-02T10:00:00Z';
  const releases = [1, 2, 3, 4, 5].map((i) => ({
    seq: i, at, type: 'BuildSlotReleased', thread: null, data: { label: 'engine tests', wait_ms: i * 1000, hold_ms: i * 10_000, outcome: 'succeeded' },
  }));
  releases.push({ seq: 6, at, type: 'BuildSlotReleased', thread: null, data: { label: 'engine tests' } });
  const board = buildScoreboard(releases, { observedAt: '2026-11-02T12:00:00Z', days: 7 });
  assert.deepEqual(board.unit_costs.build_slot['engine tests'], {
    wait_ms: { n: 5, p50: 3000, p90: 4600 },
    hold_ms: { n: 5, p50: 30_000, p90: 46_000 },
    unrecorded: 1,
  });
});

test('engine builds and frontend refreshes report their seconds', () => {
  const { events, observed_at } = load('worked-example');
  const board = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  assert.deepEqual(board.unit_costs.engine_builds, { succeeded: { n: 1, tooFew: true } });
  const other = load('other-repository');
  const refresh = buildScoreboard(other.events, { observedAt: other.observed_at, days: 7 }).unit_costs.frontend_refresh;
  assert.deepEqual(refresh, { n: 1, tooFew: true });
});

test('the window keeps changes that moved inside it', () => {
  const { events } = load('worked-example');
  const board = buildScoreboard(events, { observedAt: '2026-11-20T12:00:00Z', days: 7 });
  assert.equal(board.coverage.changes, 0);
});

test('first observed live only affects the reported timestamp', () => {
  const { events: history, observed_at } = load('other-repository');
  const events = history.filter((e) => e.seq !== 0);
  const inWindow = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  const [row] = inWindow.changes;
  assert.equal(row.first_observed_live_at, '2026-11-02T10:54:00.000Z');
  assert.equal(row.live_at, null);
  assert.equal(row.lead_time_ms, null);
  assert.equal(row.unknown, 'live-unproven');
  assert.equal(inWindow.unit_costs.frontend_refresh.n, 0);

  const afterLanding = buildScoreboard(events, { observedAt: '2026-11-09T10:53:00Z', days: 7 });
  assert.equal(afterLanding.coverage.changes, 0);
  assert.equal(afterLanding.unit_costs.frontend_refresh.n, 0);
});

test('rework counts reverts, failed applies and red main checks', () => {
  const { events, observed_at } = load('two-changes');
  const red = { seq: 99, at: '2026-11-02T13:00:00Z', type: 'MainCheckFailed', thread: null, data: { check_id: 'one' } };
  const duplicate = { ...red, seq: 100, type: 'FactoryMainCheckFailed', thread: 'trigger' };
  const next = { ...duplicate, seq: 101, data: { check_id: 'two' } };
  const stalePass = { ...duplicate, seq: 102, type: 'FactoryMainCheckPassed' };
  const board = buildScoreboard([...events, next, duplicate, red, stalePass], { observedAt: observed_at, days: 7 });
  assert.deepEqual(board.rework, { reverted: 1, apply_failed: 0, main_check_failed: 2 });
});

test('scoreboard change rows include red main commit ranges when recorded', () => {
  const events = [
    { seq: 1, at: '2026-11-02T10:00:00Z', type: 'FactoryMainCheckFailed', thread: 'trigger', data: { check_id: 'red-1', from_sha: 'aaaa111', to_sha: 'bbbb222' } },
    { seq: 2, at: '2026-11-02T10:05:00Z', type: 'ChangeProposed', thread: 'thread-a', data: { change_id: 'change-a', content: 'code', hardened: true } },
    { seq: 3, at: '2026-11-02T10:15:00Z', type: 'FactoryMainCheckPassed', thread: 'trigger', data: { check_id: 'green-1', from_sha: 'bbbb222', to_sha: 'cccc333' } },
    { seq: 4, at: '2026-11-02T10:20:00Z', type: 'ChangeApplied', thread: 'thread-a', data: { change_id: 'change-a', content: 'code' } },
  ];
  const board = buildScoreboard(events, { observedAt: '2026-11-02T11:00:00Z', days: 7 });
  assert.deepEqual(board.changes[0].red_main, [
    { start: '2026-11-02T10:05:00.000Z', end: '2026-11-02T10:15:00.000Z', from_sha: 'aaaa111', to_sha: 'bbbb222' },
  ]);
});

test('a revert inside the window counts even when its change landed before it', () => {
  const { events } = load('worked-example');
  const revert = { seq: 99, at: '2026-11-19T12:00:00Z', type: 'ChangeReverted', thread: 'thread-a', data: { change_id: 'change-a' } };
  const board = buildScoreboard([...events, revert], { observedAt: '2026-11-20T12:00:00Z', days: 7 });
  assert.equal(board.coverage.changes, 0);
  assert.equal(board.rework.reverted, 1);
});

test('suite timings read full rounds once, by shape and by suite', () => {
  const suites = { round: 'full', suites: { crates: { queued: 100, start: 110, end: 400, exit: 0 }, prose: { queued: 100, start: 100, end: 130, exit: 1 } } };
  const round = { at: '2026-11-02T10:00:00Z', type: 'HardenRunCompleted', thread: 'thread-a', data: { head_sha: 'aaaa', iteration: 1, verdict: 'fail', suites } };
  const fast = { ...round, seq: 3, data: { ...round.data, iteration: 2, suites: { ...suites, round: 'fast' } } };
  const timings = suiteTimings([{ ...round, seq: 1 }, { ...round, seq: 2 }, fast], {
    observedAt: '2026-11-02T12:00:00Z',
    days: 7,
    cargoSuites: ['crates'],
  });
  assert.deepEqual(timings.shapes, { 'cargo lane': { span_s: { n: 1, tooFew: true }, failing: 1, first_fail_to_verdict_s: { n: 1, tooFew: true } } });
  assert.deepEqual(Object.keys(timings.suites), ['crates', 'prose']);
  assert.equal(timings.suites.prose.failed, 1);
});

test('main check coverage counts recorded decisions once per full round in the window', () => {
  const observedAt = '2026-11-02T12:00:00Z';
  const fullRound = (seq, mode, reason, { at = observedAt, round = 'full', head = seq } = {}) => ({
    seq, at, type: 'HardenRunCompleted', thread: 'thread-a', data: {
      head_sha: `head-${head}`, iteration: 1, suites: {
        round, suites: { agents: { queued: 100, start: 100, end: 120, exit: 0 } },
        ...(mode === undefined ? {} : { main_check_coverage: { mode, reason } }),
      },
    },
  });
  const timings = suiteTimings([
    fullRound(1),
    fullRound(2, 'here', 'verified'),
    fullRound(3, 'here', 'verified', { head: 2 }),
    fullRound(4, 'here', 'verified'),
    fullRound(5, 'off', 'git-push-refused'),
    fullRound(6, 'off', 'probe-unreadable'),
    fullRound(7, 'another-host', 'landing-another-host'),
    fullRound(8, 'here', 'verified', { round: 'retry' }),
    fullRound(9, 'here', 'verified', { at: '2026-11-02T12:00:01Z' }),
    fullRound(10, 'off', 'git-push-refused', { at: '2026-10-26T11:59:59Z' }),
    fullRound(11, 'off', 'verified'),
  ], { observedAt, days: 7, cargoSuites: [] });
  assert.deepEqual(timings.main_check_coverage, {
    by_mode: { here: { verified: 2 }, off: { 'git-push-refused': 1, 'probe-unreadable': 1 }, 'another-host': { 'landing-another-host': 1 } },
    unrecorded: 2,
  });
});

const target = { queued: 100, start: 140, end: 150, exit: 0 };
const earlier = { queued: 100, start: 110, end: 130, exit: 0 };
const codegen = { start: 103, end: 110, exit: 0 };

for (const [name, codegenStep, predecessor, expected] of [
  ['touching steps and an unobserved prefix', codegen, earlier, { unknown: 3, codegen: 7, preceding_run: 20, gate: 10 }],
  ['no codegen', null, earlier, { unknown: 10, preceding_run: 20, gate: 10 }],
  ['missing end', codegen, { ...earlier, end: null }, { unknown: 33, codegen: 7 }],
  ['missing start', codegen, { ...earlier, start: null, exit: 1 }, { unknown: 23, codegen: 7, gate: 10 }],
  ['exit without timestamps', codegen, { ...earlier, start: null, end: null, exit: 1 }, { unknown: 33, codegen: 7 }],
  ['same-second refusal', codegen, { ...earlier, start: null, end: 110, exit: 72 }, { unknown: 3, codegen: 7, gate: 30 }],
  ['refusal without a previous end', null, { ...earlier, start: null, exit: 72 }, { unknown: 30, gate: 10 }],
  ['refused gate', codegen, { ...earlier, start: null, exit: 72 }, { unknown: 3, codegen: 7, refused_gate: 20, gate: 10 }],
  ['overlap', { ...codegen, end: 115 }, earlier, { unknown: 8, codegen: 7, preceding_run: 15, gate: 10 }],
]) {
  test(`lane wait partitions ${name}`, () => {
    const round = { codegen_step: codegenStep, suites: { earlier: predecessor, target } };
    const { parts } = laneWaitBreakdown(round, 'target', { cargo: new Set(['earlier', 'target']) });
    const totals = {};
    let cursor = target.queued;
    for (const { start, end, kind } of parts) {
      assert.equal(start, cursor);
      assert.ok(end > start);
      totals[kind] = (totals[kind] || 0) + end - start;
      cursor = end;
    }
    assert.equal(cursor, target.start);
    assert.deepEqual(totals, expected);
  });
}

test('suite timings exclude refused samples and events after the observation', () => {
  const observedAt = '2026-11-02T12:00:00Z';
  const round = {
    seq: 1, at: observedAt, type: 'HardenRunCompleted', thread: 'thread-a',
    data: { head_sha: 'aaaa', iteration: 1, verdict: 'fail', suites: {
      round: 'full', suites: { refused: { ...earlier, start: null, exit: 72 }, target },
    } },
  };
  const future = { ...round, seq: 2, at: '2026-11-02T12:00:01Z', data: { ...round.data, iteration: 2 } };
  const { suites } = suiteTimings([round, future], { observedAt, days: 7, cargoSuites: ['refused', 'target'] });
  assert.equal(suites.refused.run_s.n, 0);
  assert.equal(suites.refused.wait_s.n, 0);
  assert.equal(suites.target.run_s.n, 1);
});

const slotLabels = new Map([['earlier', ['build', 'test']]]);
function release(label, at, wait_ms = 1000, hold_ms = 4000) {
  return { at: new Date(at * 1000).toISOString(), data: { label, wait_ms, hold_ms } };
}
const buildRelease = release('build', 116);
const testRelease = release('test', 128, 2000);
for (const [name, releases, expected] of [
  ['one release per label', [buildRelease, testRelease], 3],
  ['duplicate label', [buildRelease, testRelease, release('test', 127)], null],
  ['missing wait', [buildRelease, release('test', 128, null)], null],
  ['no releases', [], null],
  ['request started too early', [release('build', 115, 3000), testRelease], null],
  ['missing second label', [buildRelease], null],
  ['overlapping requests', [buildRelease, release('test', 118)], null],
]) {
  test(`lane slot join handles ${name}`, () => {
    const round = { suites: { earlier, target } };
    const cargo = new Set(['earlier', 'target']);
    const { parts } = laneWaitBreakdown(round, 'target', { cargo, slotLabels, releases });
    const run = parts.find((p) => p.kind === 'preceding_run');
    assert.equal(run.slot_wait, expected);
    assert.equal(run.run_rest, expected === null ? null : 20 - expected);
  });
}

test('slot wait is attributed only inside the exclusive part of the run', () => {
  const round = { codegen_step: { ...codegen, end: 112 }, suites: { earlier, target } };
  const cargo = new Set(['earlier', 'target']);
  const releases = [release('build', 115, 2000, 3000), testRelease];
  const { parts } = laneWaitBreakdown(round, 'target', { cargo, slotLabels, releases });
  const run = parts.find((p) => p.kind === 'preceding_run');
  assert.equal(run.slot_wait, 2);
  assert.equal(run.slot_wait + run.run_rest, run.end - run.start);
});

test('lane wait aggregates use the same completed targets as suite timings', () => {
  const at = '2026-11-02T12:00:00Z';
  const event = {
    seq: 1, at, type: 'HardenRunCompleted', thread: 'thread-a',
    data: { head_sha: 'aaaa', iteration: 1, suites: {
      round: 'full', suites: { earlier, target: { ...target, end: null, exit: null } },
    } },
  };
  const result = suiteTimings([event], { observedAt: at, days: 7, cargoSuites: ['earlier', 'target'] });
  assert.equal(result.suites.target, undefined);
  assert.equal(result.lane_waits.target, undefined);
});
