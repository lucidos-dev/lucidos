import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { cell, fetchAll, formatText, githubBuilds, mainCheckSql, pageSql, parseArgs, pgEnv } from './report.mjs';
import { buildScoreboard, ENGINE_BUILD_LABEL, SCOREBOARD_EVIDENCE, suiteTimings } from './unit-costs.mjs';

const fixture = JSON.parse(readFileSync(new URL('./fixtures/two-changes.json', import.meta.url), 'utf8'));

function pages(rows) {
  const calls = [];
  const page = (after, limit) => {
    calls.push(after);
    return rows.filter((r) => r.seq > after).slice(0, limit);
  };
  return { page, calls };
}

test('the fetch reads every page, not one bounded slice', () => {
  const { page, calls } = pages(fixture.events);
  const rows = fetchAll(page, 5);
  assert.equal(rows.length, fixture.events.length);
  assert.deepEqual(calls, [0, 5, 10]);
  const options = { observedAt: fixture.observed_at, days: 7 };
  assert.deepEqual(buildScoreboard(rows, options), buildScoreboard(fixture.events, options));
});

test('a page that exactly fills the limit asks once more', () => {
  const { page, calls } = pages(fixture.events.slice(0, 10));
  assert.equal(fetchAll(page, 5).length, 10);
  assert.deepEqual(calls, [0, 5, 10]);
});

test('the page query selects the declared evidence after a sequence', () => {
  const sql = pageSql(SCOREBOARD_EVIDENCE, 42, 100);
  assert.match(sql, /e\.sequence > 42/);
  assert.match(sql, /limit 100/);
  for (const type of Object.keys(SCOREBOARD_EVIDENCE)) assert.ok(sql.includes(`'${type}'`), type);
  assert.match(sql, /'HardeningStarted' then jsonb_build_object\('head_sha', p->'head_sha', 'iteration', p->'iteration', 'tier', p->'tier'\)/);
  assert.match(sql, /'FactoryMainCheckFailed' then jsonb_build_object\('check_id', p->'check_id', 'from_sha', p->'from_sha', 'to_sha', p->'to_sha', 'superseded_by_fix', p->'superseded_by_fix'\)/);
  assert.match(sql, /'FactoryMainCheckPassed' then jsonb_build_object\('check_id', p->'check_id', 'from_sha', p->'from_sha', 'to_sha', p->'to_sha'\)/);
  assert.throws(() => pageSql(SCOREBOARD_EVIDENCE, '1; drop table events', 100), /integers/);
});

test('main check timing SQL reads both payload families and chooses one verdict per check', () => {
  const sql = mainCheckSql("TIMESTAMPTZ '2026-11-02 00:00:00Z'");
  assert.match(sql, /payload->>'type' = e.event_type and e.payload \? 'data'/);
  assert.match(sql, /'MainCheckStarted', 'FactoryMainCheckStarted'/);
  assert.match(sql, /when 'FactoryMainCheckPassed' then 'MainCheckPassed'/);
  assert.match(sql, /when 'FactoryMainCheckFailed' then 'MainCheckFailed'/);
  assert.match(sql, /distinct on \(id\).*sequence/);
  assert.match(sql, /order by id, sequence/);
});

test('the database URL becomes PG variables, read-only, and never an argument', () => {
  const env = pgEnv('postgresql://agent:s%40cret@127.0.0.1:5435/example_db?options=-c%20statement_timeout%3D0');
  assert.deepEqual(env, {
    PGHOST: '127.0.0.1',
    PGPORT: '5435',
    PGUSER: 'agent',
    PGPASSWORD: 's@cret',
    PGDATABASE: 'example_db',
    PGOPTIONS: '-c statement_timeout=0 -c default_transaction_read_only=on',
  });
  assert.equal(pgEnv('postgres://localhost/db').PGOPTIONS, '-c default_transaction_read_only=on');
  assert.throws(() => pgEnv('postgresql://localhost/db?target_session_attrs=any'), /target_session_attrs/);
  assert.throws(() => pgEnv('mysql://localhost/db'), /not a postgres URL/);
});

test('arguments: days, json, and nothing unknown', () => {
  assert.deepEqual(parseArgs(['--days', '30', '--json']), { days: 30, json: true, timingsLog: null, cargoSuites: [], slotLabels: new Map() });
  assert.deepEqual(parseArgs(['--cargo-suites', 'crates lint']).cargoSuites, ['crates', 'lint']);
  const labels = parseArgs(['--slot-labels', 'engine\tengine test build\nengine\tengine tests']).slotLabels;
  assert.deepEqual(labels.get('engine'), ['engine test build', 'engine tests']);
  assert.throws(() => parseArgs(['--days', 'week']), /whole number/);
  assert.throws(() => parseArgs(['--since']), /unknown argument/);
});

test('the text report shows the count behind every aggregate', () => {
  const report = {
    ...buildScoreboard(fixture.events, { observedAt: fixture.observed_at, days: 7 }),
    crate_graph: 'unavailable',
    harden_suites: suiteTimings(fixture.events, { observedAt: fixture.observed_at, days: 7, cargoSuites: [] }),
    main_check_seconds: {},
    lane_batches: {},
    github_build_seconds: { unavailable: 'no timings log path' },
    perf_samples: { unavailable: 'the lucidos command is not on PATH', notes: [] },
  };
  const text = formatText(report);
  assert.match(text, /App speed samples[^\n]*\nunavailable: the lucidos command is not on PATH/);
  assert.match(text, /lead time\s+too few \(n=2\)/);
  assert.match(text, /changes 2, lead time known for 2/);
  assert.match(text, /reverted 1, apply failed 0, main check failed 0/);
  assert.doesNotMatch(text, /p50 \S+ p90/, 'two changes never yield a median');
  assert.equal(cell({ n: 6, p50: 120_000, p90: 300_000 }), 'n=6 p50 2.0 p90 5.0');
});

test('the report separates build completions from engine changes and shows missing joins', () => {
  const { events, observed_at } = JSON.parse(readFileSync(new URL('./fixtures/worked-example.json', import.meta.url), 'utf8'));
  const request_id = 'example-lease';
  events.push(
    { seq: 9.1, at: '2026-11-02T11:34:00Z', type: 'BuildSlotStepCompleted', data: { label: ENGINE_BUILD_LABEL, request_id, duration_ms: 180_000 } },
    { seq: 9.2, at: '2026-11-02T11:37:00Z', type: 'BuildSlotReleased', data: { label: `${ENGINE_BUILD_LABEL} (debug)`, request_id, wait_ms: 1000, hold_ms: 360_000 } },
    { seq: 12, at: '2026-11-02T11:58:00Z', type: 'EngineBuildCompleted', data: { outcome: 'failed', duration_ms: 5000 } },
  );
  const report = buildScoreboard(events, { observedAt: observed_at, days: 7 });
  const { builds, changes } = report.unit_costs.engine_build_breakdown;
  assert.equal(builds.by_outcome.succeeded.parts.compile.n, 1);
  assert.equal(changes.records[0].build_seq, 10);
  const text = formatBuildReport(report);
  assert.match(text, /Engine build breakdown: per build completion \(minutes\)/);
  assert.match(text, /succeeded: joined 1\/1 builds; missing: none; attempts: 1=1/);
  assert.match(text, /failed: joined 0\/1 builds; missing: no-lease 1/);
  assert.match(text, /succeeded\s+compile\s+1\s+-\s+-/);
  assert.match(text, /Engine build breakdown: per engine change \(minutes\)/);
  assert.match(text, /covered 1\/1 engine changes; missing: none; sole 1, shared 0/);
  assert.match(text, /start delay\s+1\s+-\s+-/);
});

test('the report says when neither build nor change evidence is on record', () => {
  const report = buildScoreboard([], { observedAt: fixture.observed_at, days: 7 });
  const text = formatBuildReport(report);
  assert.match(text, /per build completion \(minutes\)\nNo build completions on record/);
  assert.match(text, /per engine change \(minutes\)\ncovered 0\/0 engine changes; missing: none/);
  assert.doesNotMatch(text, /(?:compile|start delay)\s+0\s+-/);
});

test('the ready-to-land report shows independent counts and includes ties at p90', () => {
  const events = [[1, 0], [2, 2], [3, 3], [20, 11], [20, 10], [20, 1]].flatMap(([span, wait], i) => {
    const thread = `thread-${i}`;
    const event = (step, minute, type, data) => ({ seq: 4 * i + step, at: `2026-11-02T10:${String(minute).padStart(2, '0')}:00Z`, thread, type, data });
    return [
      event(1, 0, 'ChangeProposed', { change_id: `change-${i}`, hardened: true }),
      event(2, wait, 'MessageReceived', { mode: 'human' }),
      event(3, span, 'ChangeQueued', { change_id: `change-${i}` }),
    ];
  });
  const discarded = JSON.parse(readFileSync(new URL('./fixtures/discarded-ready-to-land.json', import.meta.url), 'utf8'));
  events.push(...discarded.events);
  const report = buildScoreboard(events, { observedAt: fixture.observed_at, days: 7 });
  assert.deepEqual(report.unit_costs.ready_to_land_breakdown.longest, { visits: 3, apply_majority: 1 });
  const text = formatBuildReport(report);
  const stages = text.split('== Stages')[1].split('== Changes')[0];
  assert.match(stages, /Ready-to-land breakdown \(minutes\)/);
  assert.match(stages, /6\/7 closed visits across 6 changes; 0 repeat visits across 0 changes/);
  assert.match(stages, /5 with Apply wait, 0 with standing Apply at entry, 1 other with no Apply wait/);
  assert.match(stages, /0 open, 0 unknown, 1 missing \(discarded 1\)/);
  assert.match(stages, /^visit\s+6\s+11.5\s+20.0$/m);
  assert.match(stages, /^Apply wait when recorded\s+5\s+3.0\s+10.6$/m);
  assert.match(stages, /Of 3 visits at or above p90, Apply wait took most of 1\./);
});

test('the ready-to-land report shows zero coverage and dashes in an empty window', () => {
  const report = buildScoreboard([], { observedAt: fixture.observed_at, days: 7 });
  const text = formatBuildReport(report);
  assert.match(text, /0\/0 closed visits across 0 changes/);
  assert.match(text, /^Apply wait when recorded\s+0\s+-\s+-$/m);
  assert.match(text, /Visits at or above p90: - \(too few closed visits\)/);
});

test('frontend refresh coverage names paths, proof events and independent intervals', () => {
  const events = [
    ['ServedFrontendCommitChanged', { source_commit: '0000000000' }],
    ['ChangeApplied', { change_id: 'frontend', content: 'code', client_update: true, landing_merge_sha: 'aaaaaaaaaa' }, 'thread-a'],
    ['EngineBuildCompleted', { outcome: 'succeeded', duration_ms: 60_000, built_head: 'aaaaaaaaaa' }],
    ['EngineVersionActivated', { build_id: 'bbbbbbbbbb-test', frontend_source_commit: 'aaaaaaaaaa' }],
  ].map(([type, data, thread = null], i) => ({ seq: i + 1, at: `2026-11-02T10:0${i}:00Z`, type, data, thread }));
  const report = buildScoreboard(events, { observedAt: fixture.observed_at, days: 7 });
  const text = formatBuildReport(report).split('Frontend refresh breakdown (minutes)')[1]?.split('build slot by label')[0];
  assert.ok(text);
  assert.match(text, /ServedFrontendCommitChanged: none on record/);
  assert.match(text, /EngineVersionActivated: too few \(n=1\); proof events 1; largest shared group 1; unknown: no-activated-build 1/);
  assert.match(text, /Apply to covering build\s+too few \(n=1\)/);
  assert.match(text, /Covering build to activated build\s+none on record/);
  assert.match(text, /After activated build\s+none on record/);
  assert.match(text, /Engine change pending at Apply: 0\/0 with known status/);
  assert.doesNotMatch(text, /user wait|switch wait|deferr/i);
});

test('frontend refresh lists both paths in an empty window', () => {
  const report = buildScoreboard([], { observedAt: fixture.observed_at, days: 7 });
  const text = formatBuildReport(report);
  assert.match(text, /ServedFrontendCommitChanged: none on record/);
  assert.match(text, /EngineVersionActivated: none on record/);
});

function formatBuildReport(report) {
  return formatText({
    ...report,
    harden_suites: suiteTimings([], { observedAt: report.observed_at, days: report.days, cargoSuites: [] }),
    main_check_seconds: {}, lane_batches: {},
    github_build_seconds: {}, perf_samples: { rollup: [], notes: [] },
  });
}

test('GitHub build jobs read this host timings log within the window', () => {
  const lines = [
    JSON.stringify({ pushed_at: '2026-11-02T10:00:00Z', jobs: [{ name: 'build-engine', conclusion: 'success', run_secs: 600 }, { name: 'test', conclusion: 'success', run_secs: 5 }] }),
    JSON.stringify({ pushed_at: '2026-10-01T10:00:00Z', jobs: [{ name: 'build-engine', conclusion: 'success', run_secs: 900 }] }),
    'not json',
  ].join('\n');
  assert.deepEqual(githubBuilds(lines, { observedMs: Date.parse('2026-11-02T12:00:00Z'), days: 7 }), {
    'build-engine': { n: 1, tooFew: true },
  });
});

test('lab medians and counts are displayed per host and run', () => {
  const report = {
    ...buildScoreboard(fixture.events, { observedAt: fixture.observed_at, days: 7 }),
    harden_suites: suiteTimings(fixture.events, { observedAt: fixture.observed_at, days: 7, cargoSuites: [] }),
    main_check_seconds: {},
    lane_batches: {},
    github_build_seconds: { unavailable: 'no timings log' },
    perf_samples: { unavailable: 'no diagnostic log', notes: [] },
    lab_runs: [
      { kind: 'build', at: '2026-11-22', status: 'completed', host: {
        fingerprint: 'first-host', os: 'linux', architecture: 'arm64', cores: 10, memory_bytes: 48 * 1024 ** 3, toolchain: 'rustc 1',
      }, measurements: { build: { median: 2, samples: [1, 2, 3], unit: 'seconds' } } },
      { kind: 'app', at: '2026-11-22', status: 'deferred', host: {
        fingerprint: 'second-host', os: 'darwin', architecture: 'arm64', cores: 8, memory_bytes: 32 * 1024 ** 3, toolchain: 'v24',
      }, next_step: 'setup' },
    ],
  };
  const text = formatText(report);
  assert.match(text, /first-host.*linux arm64.*10 cores.*48 GiB.*rustc 1.*build.*2 seconds.*3/);
  assert.match(text, /second-host.*darwin arm64.*8 cores.*32 GiB.*v24.*setup.*deferred/);
});

test('the report shows recorded main check coverage beside full-round timings', () => {
  const at = fixture.observed_at;
  const round = (seq, decision) => ({
    seq, at, type: 'HardenRunCompleted', thread: 'thread-a', data: {
      head_sha: `head-${seq}`, iteration: 1, suites: {
        round: 'full', suites: {}, main_check_coverage: decision,
      },
    },
  });
  const text = formatText({
    ...buildScoreboard(fixture.events, { observedAt: at, days: 7 }),
    harden_suites: suiteTimings([
      round(1), round(2, { mode: 'off', reason: 'git-push-refused' }), round(3, { mode: 'off', reason: 'git-push-refused' }),
    ], { observedAt: at, days: 7, cargoSuites: [] }),
    main_check_seconds: {},
    lane_batches: {},
    github_build_seconds: { unavailable: 'no timings log' },
    perf_samples: { unavailable: 'no diagnostic log', notes: [] },
  });
  assert.match(text, /Main check coverage, full rounds/);
  assert.match(text, /^off\s+git-push-refused\s+2$/m);
  assert.match(text, /^unrecorded\s+-\s+1$/m);
});

test('the report shows lane components, predecessor gaps and slot join coverage', () => {
  const at = '2026-11-02T12:00:00Z';
  const round = {
    seq: 1, at, type: 'HardenRunCompleted', thread: 'thread-a',
    data: { head_sha: 'aaaa', iteration: 1, suites: {
      round: 'full', codegen_step: { start: 100, end: 103, exit: 0 },
      suites: {
        crates: { queued: 100, start: 104, end: 110, exit: 0 },
        confinement: { queued: 100, start: 111, end: 115, exit: 0 },
      },
    } },
  };
  const release = {
    seq: 2, at: '1970-01-01T00:01:49Z', type: 'BuildSlotReleased',
    data: { label: 'crates slot', wait_ms: 1000, hold_ms: 3000 },
  };
  const harden_suites = suiteTimings([round, release], {
    observedAt: at, days: 7, cargoSuites: ['crates', 'confinement'],
    slotLabels: new Map([['crates', ['crates slot']]]),
  });
  const lane = harden_suites.lane_waits.confinement;
  assert.equal(lane.rounds, 1);
  assert.deepEqual(lane.slot_join, { joined: 1, eligible: 1 });
  assert.deepEqual(lane.immediate_predecessor.counts, { crates: 1 });
  assert.equal(lane.by_predecessor.crates.slot_wait_s.n, 1);
  assert.deepEqual(Object.values(lane.seconds).map((s) => s.n), [1, 1, 1, 1, 1]);

  const text = formatText({
    ...buildScoreboard(fixture.events, { observedAt: fixture.observed_at, days: 7 }),
    harden_suites,
    main_check_seconds: {},
    lane_batches: {},
    github_build_seconds: { unavailable: 'no timings log' },
    perf_samples: { unavailable: 'no diagnostic log', notes: [] },
  });
  assert.match(text, /Cargo lane wait for confinement, full rounds \(seconds\)/);
  assert.match(text, /1\/1 eligible rounds/);
  assert.match(text, /refused_gate\s+too few \(n=1\)/);
  assert.match(text, /Immediate predecessor: crates \(1\). Gap: too few \(n=1\)/);
});
