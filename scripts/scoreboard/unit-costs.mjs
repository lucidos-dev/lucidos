import { readFileSync } from 'node:fs';
import { deriveChanges, dropReemits, mergeEvidence, unionLength, USER_WAITS } from './stage-rules.mjs';
import { LUCIDOS_STAGE_MAP, MAIN_CHECK_OUTCOMES, mainCheckVerdicts } from './lucidos-stage-map.mjs';
import { frontendRefreshBreakdown } from './frontend-refresh.mjs';
import { countBy, summarize, TOO_FEW_BELOW } from './statistics.mjs';

export { summarize, TOO_FEW_BELOW };
export const ENGINE_BUILD_LABEL = 'engine build';
export const FRESH_ENGINE_BUILD_LABEL = `fresh ${ENGINE_BUILD_LABEL}`;
const ENGINE_BUILD_LEASE_LABEL = new RegExp(`^${ENGINE_BUILD_LABEL} \\([\\w-]+\\)$`);

export function isEngineBuildLeaseLabel(label) {
  return ENGINE_BUILD_LEASE_LABEL.test(label);
}

export const SCOREBOARD_EVIDENCE = mergeEvidence(LUCIDOS_STAGE_MAP.evidence, {
  ChangeProposed: ['files'],
  ChangeApplied: ['commits'],
  HandoffCheckpointReached: ['name', 'progress'],
  CodingAgentSettingsChanged: ['coding_agent', 'model', 'reasoning_effort'],
  MessageReceived: ['mode'],
  BuildSlotReleased: ['label', 'wait_ms', 'hold_ms', 'outcome', 'request_id', 'class'],
  BuildSlotStepCompleted: ['label', 'request_id', 'duration_ms', 'outcome'],
});

const COMMIT_KINDS = ['feat', 'fix', 'perf', 'refactor', 'test', 'docs', 'chore', 'build', 'ci', 'style', 'revert'];
const DAY_MS = 86_400_000;

const NOT_FAILED_EXITS = new Set([0, 72, 75]);
const COVERAGE_MODES_BY_REASON = JSON.parse(readFileSync(new URL('../main-check-factory/coverage-reasons.json', import.meta.url), 'utf8'));

function landsCode(row) {
  return row.change.landedAt != null && row.change.content !== 'plan-only';
}

export function buildScoreboard(events, { observedAt, days, crates = null }) {
  const now = Date.parse(observedAt);
  const since = now - days * DAY_MS;
  const changes = deriveChanges(events, { map: LUCIDOS_STAGE_MAP, observedAt });
  const threads = threadContext(events);
  const inWindow = changes.filter((c) => endOf(c) >= since);
  const rows = inWindow.map((c) => changeRow(c, { threads, crates }));
  const landedCode = rows.filter(landsCode);
  const distinct = dropReemits(events, LUCIDOS_STAGE_MAP.reemitted);
  const after = (e) => Date.parse(e.at) >= since;
  return {
    observed_at: new Date(now).toISOString(),
    days,
    too_few_below: TOO_FEW_BELOW,
    coverage: coverage(rows),
    lead_time: summarize(known(rows).map((r) => r.change.leadTime.ms)),
    waits: summarize(known(rows).map((r) => r.change.leadTime.waitMs)),
    stages: stageTimes(rows),
    classes: classTable(rows),
    unit_costs: {
      ready_to_land_breakdown: readyToLandBreakdown(rows),
      rounds_per_change: summarize(landedCode.map((r) => r.rounds.length)),
      changes_without_rounds: landedCode.filter((r) => r.rounds.length === 0).length,
      failed_phases: countBy(rows.flatMap((r) => r.rounds.filter((x) => x.verdict === 'fail').map((x) => x.failed_phase || 'unnamed'))),
      round_seconds: roundSecondsSummary(rows),
      build_slot: slotHolds(distinct.filter((e) => e.type === 'BuildSlotReleased' && after(e))),
      engine_builds: engineBuilds(distinct.filter((e) => e.type === 'EngineBuildCompleted' && after(e))),
      engine_build_breakdown: {
        builds: engineBuildBreakdown(distinct, { since, now }),
        changes: engineChangeBreakdown(inWindow, distinct, { now }),
      },
      frontend_refresh: summarize(rows.filter((r) => r.scope === 'frontend' && r.change.liveAt != null).map((r) => r.change.liveAt - r.change.landedAt)),
      frontend_refresh_breakdown: frontendRefreshBreakdown(landedCode, changes, distinct),
    },
    rework: {
      reverted: distinct.filter((e) => e.type === 'ChangeReverted' && after(e)).length,
      apply_failed: distinct.filter((e) => e.type === 'ChangeApplyFailed' && after(e)).length,
      main_check_failed: mainCheckVerdicts(distinct.slice().sort((a, b) => a.seq - b.seq))
        .filter((e) => MAIN_CHECK_OUTCOMES[e.type] === 'MainCheckFailed' && after(e)).length,
    },
    changes: rows.map(publicRow),
  };
}

function endOf(change) {
  return change.liveAt ?? change.landedAt ?? Date.parse(change.events.at(-1).at);
}

function known(rows) {
  return rows.filter((r) => r.change.leadTime.ms != null);
}

function coverage(rows) {
  return {
    changes: rows.length,
    lead_time_known: known(rows).length,
    lead_time_unknown: countBy(rows.filter((r) => r.change.leadTime.unknown).map((r) => r.change.leadTime.unknown)),
  };
}

function stageTimes(rows) {
  const stages = {};
  const slot = (name) => (stages[name] ||= { durations: [], unknown: 0, open: 0 });
  for (const { change } of rows) {
    for (const v of change.visits) {
      if (v.stage === 'live') continue;
      if (v.endUnknown) slot(v.stage).unknown++;
      else if (v.censored) slot(v.stage).open++;
      else if (v.end != null) slot(v.stage).durations.push(v.end - v.start);
    }
    for (const s of change.unknownStages) slot(s).unknown++;
  }
  const order = LUCIDOS_STAGE_MAP.stages.map((s) => s.name).filter((s) => stages[s]);
  return Object.fromEntries(order.map((s) => [s, { visits: summarize(stages[s].durations), unknown: stages[s].unknown, open: stages[s].open }]));
}

export function readyToLandBreakdown(rows) {
  const records = [];
  const coverage = {
    visits: 0, closed: 0, changes: 0, repeat_visits: 0, changes_with_repeats: 0,
    with_apply_wait: 0, standing_apply_at_entry: 0, no_apply_wait_other: 0,
    open: 0, unknown: 0, missing: {}, clipped: 0,
  };
  for (const { change } of rows) {
    const visits = change.visits.filter((v) => v.stage === 'ready-to-land');
    if (!visits.length) continue;
    const waits = change.conditions.filter((c) => c.kind === 'apply' && c.end != null);
    let closed = 0;
    for (const [index, visit] of visits.entries()) {
      const { start, end, armedAtEntry = false } = visit;
      const state = visit.endUnknown ? 'unknown' : visit.censored ? 'open' : end == null ? 'missing' : 'closed';
      let visitMs = null;
      let applyMs = null;
      if (state === 'missing') coverage.missing[change.end] = (coverage.missing[change.end] ?? 0) + 1;
      else coverage[state]++;
      if (state === 'closed') {
        closed++;
        visitMs = end - start;
        const intervals = [];
        for (const wait of waits) {
          const from = Math.max(start, wait.start);
          const to = Math.min(end, wait.end);
          if (to <= from) continue;
          if (from !== wait.start || to !== wait.end) coverage.clipped++;
          intervals.push([from, to]);
        }
        applyMs = unionLength(intervals);
        if (applyMs > 0) coverage.with_apply_wait++;
        if (armedAtEntry) coverage.standing_apply_at_entry++;
        else if (applyMs === 0) coverage.no_apply_wait_other++;
      }
      records.push({
        thread: change.thread, change_id: change.changeId, index, start, end,
        visit_ms: visitMs, apply_wait_ms: applyMs, rest_ms: visitMs == null ? null : visitMs - applyMs,
        standing_apply_at_entry: armedAtEntry, state,
      });
    }
    if (closed > 0) coverage.changes++;
    if (closed > 1) {
      coverage.repeat_visits += closed - 1;
      coverage.changes_with_repeats++;
    }
  }
  coverage.visits = records.length;
  const closedVisits = records.filter((v) => v.state === 'closed');
  const parts = {
    visit: summarize(closedVisits.map((v) => v.visit_ms)),
    apply_wait: summarize(closedVisits.map((v) => v.apply_wait_ms)),
    rest: summarize(closedVisits.map((v) => v.rest_ms)),
    apply_wait_when_recorded: summarize(closedVisits.filter((v) => v.apply_wait_ms > 0).map((v) => v.apply_wait_ms)),
  };
  const longest = parts.visit.tooFew ? [] : closedVisits.filter((v) => v.visit_ms >= parts.visit.p90);
  return {
    coverage, parts,
    longest: { visits: longest.length, apply_majority: longest.filter((v) => v.apply_wait_ms > v.rest_ms).length },
    records,
  };
}

function changeRow(change, { threads, crates }) {
  const rounds = change.events.filter((e) => e.type === 'HardenRunCompleted').map((e) => e.data);
  const classes = classify(change, { threads, crates });
  return { change, rounds, roundSeconds: roundSeconds(change), scope: classes.engine_or_frontend, classes };
}

function publicRow({ change, rounds, classes }) {
  const visible = (ms) => (ms == null ? null : new Date(ms).toISOString());
  const redMain = change.conditions.filter(c => c.kind === 'red-main')
    .map(({ start, end, from_sha, to_sha, censored }) => ({
      start: visible(start),
      end: visible(end),
      ...(from_sha && { from_sha }),
      ...(to_sha && { to_sha }),
      ...(censored && { censored }),
    }));
  return {
    thread: change.thread,
    change_id: change.changeId,
    end: change.end,
    stage: change.visits.at(-1)?.stage ?? null,
    first_plan_fact: visible(change.firstPlanFact),
    landed_at: visible(change.landedAt),
    live_at: visible(change.liveAt),
    first_observed_live_at: visible(change.firstObservedLiveAt),
    lead_time_ms: change.leadTime.ms ?? null,
    wait_ms: change.leadTime.waitMs ?? null,
    unknown: change.leadTime.unknown ?? null,
    hardening_ms: sumStage(change, 'hardening'),
    unknown_stages: change.unknownStages,
    rounds: rounds.length,
    waits: countBy(change.conditions.filter((c) => USER_WAITS.has(c.kind)).map((c) => c.kind)),
    ...(redMain.length && { red_main: redMain }),
    classes,
  };
}

function sumStage(change, stage) {
  if (change.unknownStages.includes(stage)) return null;
  const visits = change.visits.filter((v) => v.stage === stage);
  if (!visits.length || visits.some((v) => v.end == null)) return null;
  return visits.reduce((t, v) => t + v.end - v.start, 0);
}

function roundSeconds(change) {
  const spans = [];
  let started = null;
  for (const e of change.events) {
    if (e.type === 'HardeningStarted') started = e;
    if (e.type === 'HardenRunCompleted' && started) {
      spans.push((Date.parse(e.at) - Date.parse(started.at)) / 1000);
      started = null;
    }
  }
  return spans;
}

function roundSecondsSummary(rows) {
  const spans = rows.flatMap((r) => r.roundSeconds);
  const rounds = rows.reduce((n, r) => n + r.rounds.length, 0);
  return { ...summarize(spans), without_start: rounds - spans.length };
}

function slotHolds(releases) {
  const byLabel = {};
  for (const { data } of releases) {
    const label = data.label || 'unlabelled';
    const entry = (byLabel[label] ||= { waits: [], holds: [], unrecorded: 0 });
    if (Number.isFinite(data.wait_ms) && Number.isFinite(data.hold_ms)) {
      entry.waits.push(data.wait_ms);
      entry.holds.push(data.hold_ms);
    } else {
      entry.unrecorded++;
    }
  }
  return Object.fromEntries(
    Object.keys(byLabel)
      .sort()
      .map((label) => {
        const { waits, holds, unrecorded } = byLabel[label];
        return [label, { wait_ms: summarize(waits), hold_ms: summarize(holds), unrecorded }];
      }),
  );
}

function engineBuilds(builds) {
  const byOutcome = {};
  for (const { data } of builds) (byOutcome[data.outcome || 'unknown'] ||= []).push(data.duration_ms);
  return Object.fromEntries(Object.keys(byOutcome).sort().map((o) => [o, summarize(byOutcome[o])]));
}

const BUILD_PARTS = ['duration', 'slot_wait', 'hold', 'compile', 'in_slot_rest', 'retry', 'outside_slot'];
const SKIPPED_LOCKED = 'skipped-locked';

export function engineBuildBreakdown(events, { since, now }) {
  const windows = [];
  const releases = [];
  const steps = new Map();
  let skipped_locked = 0;
  for (const event of events) {
    const { type, data } = event;
    const end = Date.parse(event.at);
    if (!(end <= now)) continue;
    if (type === 'EngineBuildCompleted') {
      if (data.outcome === SKIPPED_LOCKED) skipped_locked += Number(end >= since);
      else windows.push(buildWindow(event));
    } else if (type === 'BuildSlotReleased' && isEngineBuildLeaseLabel(data.label)) {
      releases.push(event);
    } else if (type === 'BuildSlotStepCompleted' && data.request_id != null &&
      (data.label === ENGINE_BUILD_LABEL || data.label === FRESH_ENGINE_BUILD_LABEL || isEngineBuildLeaseLabel(data.label))) {
      if (!steps.has(data.request_id)) steps.set(data.request_id, []);
      steps.get(data.request_id).push(data.duration_ms);
    }
  }
  const leaseClaims = new Map();
  const buildRequests = new Map();
  for (const build of windows) {
    if (build.start == null) continue;
    const matched = containedSlotRequests(releases, build.start, build.end).sort((a, b) => a.start - b.start);
    buildRequests.set(build, matched);
    for (const r of matched) leaseClaims.set(r.event, (leaseClaims.get(r.event) ?? 0) + 1);
  }
  const groups = new Map();
  for (const build of windows) {
    if (build.end < since) continue;
    const outcome = build.event.data.outcome || 'unknown';
    if (!groups.has(outcome)) groups.set(outcome, []);
    groups.get(outcome).push(measureBuild(build, windows, buildRequests.get(build) ?? [], leaseClaims, steps));
  }
  const by_outcome = Object.fromEntries([...groups.keys()].sort().map((outcome) => {
    const samples = groups.get(outcome);
    return [outcome, {
      coverage: {
        total: samples.length,
        joined: samples.filter((s) => s.reason == null).length,
        missing: countBy(samples.flatMap((s) => s.reason == null ? [] : [s.reason])),
        attempts: countBy(samples.flatMap((s) => s.attempts == null ? [] : [s.attempts])),
      },
      parts: Object.fromEntries(BUILD_PARTS.map((part) => [part, summarize(samples.map((s) => s[part]))])),
    }];
  }));
  return { by_outcome, skipped_locked };
}

function buildWindow(event) {
  const end = Date.parse(event.at);
  const duration = nonNegativeMs(event.data.duration_ms) ? event.data.duration_ms : null;
  return { event, end, duration, start: Number.isFinite(end) && duration != null ? end - duration : null };
}

function nonNegativeMs(value) {
  return Number.isFinite(value) && value >= 0;
}

function measureBuild(build, windows, requests, leaseClaims, steps) {
  const { start, end, duration } = build;
  const unknown = { duration, slot_wait: null, hold: null, compile: null, in_slot_rest: null, retry: null, outside_slot: null, attempts: null };
  if (start == null) return { ...unknown, reason: 'no-build-duration' };
  if (windows.some((w) => w !== build && w.start != null && Math.max(start, w.start) < Math.min(end, w.end))) {
    return { ...unknown, reason: 'ambiguous' };
  }
  const first = requests[0];
  if (!first) return { ...unknown, reason: 'no-lease' };
  const retry = requests.at(-1).end - first.end;
  const { wait_ms: slot_wait, hold_ms: hold, request_id } = first.data;
  const outside_slot = duration - slot_wait - hold - retry;
  if (overlappingRequests(requests) || requests.some((r) => leaseClaims.get(r.event) > 1) || outside_slot < 0) {
    return { ...unknown, reason: 'ambiguous' };
  }
  const durations = steps.get(request_id);
  const cargo = durations?.every(nonNegativeMs) ? durations.reduce((sum, ms) => sum + ms, 0) : null;
  const compile = cargo != null && cargo <= hold ? cargo : null;
  return {
    duration, slot_wait, hold, compile, retry, outside_slot, attempts: requests.length,
    in_slot_rest: compile == null ? null : hold - compile,
    reason: compile == null ? 'no-step' : null,
  };
}

const CHANGE_BUILD_PARTS = ['queue', 'behind_build', 'start_delay', 'build_time'];

export function engineChangeBreakdown(changes, events, { now }) {
  const windows = events.filter((e) => e.type === 'EngineBuildCompleted' && e.thread == null && e.data.outcome !== SKIPPED_LOCKED)
    .map(buildWindow).filter((w) => w.start != null && w.end <= now);
  const records = changes.filter((c) => c.engineBuild != null && c.landedAt <= now).map((c) => measureChangeBuild(c, windows));
  const covered = records.filter((r) => r.reason == null);
  const sharing = countBy(covered.map((r) => r.build_seq));
  for (const r of covered) r.sharing = sharing[r.build_seq];
  const shared = covered.filter((r) => r.sharing > 1).length;
  return {
    coverage: {
      total: records.length, covered: covered.length,
      missing: countBy(records.filter((r) => r.reason != null).map((r) => r.reason)),
      sole: covered.length - shared, shared, timing: countBy(covered.map((r) => r.timing)),
    },
    parts: Object.fromEntries(CHANGE_BUILD_PARTS.map((part) => [part, summarize(covered.map((r) => r[part]))])),
    records,
  };
}

function measureChangeBuild(change, windows) {
  const { build, reason } = change.engineBuild;
  const { landedAt, changeId: change_id, thread } = change;
  const identity = { thread, change_id };
  const window = build == null ? null : buildWindow(build);
  if (window?.start == null || !(window.end >= landedAt)) {
    return {
      ...identity, build_seq: null, sharing: null, timing: null,
      queue: null, behind_build: null, start_delay: null, build_time: null,
      reason: build == null ? (reason ?? 'no-covering-build') : (window.start == null ? 'no-build-duration' : 'invalid-build-window'),
    };
  }
  const { start, end } = window;
  const queue = Math.max(0, start - landedAt);
  const behind_build = queue === 0 ? 0 : unionLength(windows.filter((w) => w.event.seq < build.seq)
    .map((w) => [Math.max(landedAt, w.start), Math.min(start, w.end)]));
  return {
    ...identity, build_seq: build.seq, sharing: null, reason: null,
    timing: start < landedAt ? 'joined-in-flight' : 'started-after-landing',
    queue, behind_build, start_delay: queue - behind_build, build_time: end - Math.max(start, landedAt),
  };
}

function threadContext(events) {
  const threads = new Map();
  const of = (id) => threads.get(id) || threads.set(id, { origin: null, settings: [] }).get(id);
  for (const e of [...events].sort((a, b) => a.seq - b.seq)) {
    if (e.thread == null) continue;
    if (e.type === 'MessageReceived' && of(e.thread).origin == null) of(e.thread).origin = e.data.mode ?? null;
    if (e.type === 'CodingAgentSettingsChanged') of(e.thread).settings.push(e);
  }
  return threads;
}

export function classify(change, { threads, crates }) {
  const thread = threads.get(change.thread) || { origin: null, settings: [] };
  const terminal = change.events.find((e) => (e.type === 'ChangeApplied' || e.type === 'ChangeDiscarded') && e.data.change_id === change.changeId);
  const lastSeq = (terminal ?? change.events.at(-1)).seq;
  const proposal = lastEvent(change.events, 'ChangeProposed');
  const applied = change.landedAt != null ? lastEvent(change.events, 'ChangeApplied') : null;
  const settings = thread.settings.filter((e) => e.seq <= lastSeq);
  const phases = change.events
    .filter((e) => e.type === 'HandoffCheckpointReached' && e.data.name === 'phase-commit')
    .map((e) => e.data.progress?.total)
    .filter(Number.isFinite);
  return {
    plan_path: planPath(change),
    phases: phases.length ? String(Math.max(...phases)) : 'none',
    engine_or_frontend: scopeOf(applied?.data, proposal?.data),
    deepest_crate: deepestCrate(proposal?.data.files, crates),
    kind: commitKind(applied?.data.commits),
    agent: agentOf(settings),
    started_by: thread.origin || 'unknown',
  };
}

function agentOf(settings) {
  const latest = (field) => settings.findLast((e) => e.data[field] != null)?.data[field];
  const parts = ['coding_agent', 'model', 'reasoning_effort'].map(latest).filter(Boolean);
  return parts.length ? parts.join(' ') : 'unknown';
}

function planPath(change) {
  const plans = change.events.filter((e) => e.type === 'PlanStarted' || e.type === 'PlanProposed' || e.type === 'PlanApproved');
  if (plans.some((e) => e.data.kind === 'design')) return 'design first';
  return plans.length ? 'implementation plan' : 'none';
}

function scopeOf(applied, proposal) {
  if (applied) return applied.requires_restart ? 'engine' : applied.client_update ? 'frontend' : 'neither';
  return proposal?.requires_restart ? 'engine' : 'unknown';
}

function deepestCrate(files, crates) {
  if (!crates || !Array.isArray(files)) return 'unknown';
  const touched = [...new Set(files.map((f) => crates.crateOf(f)).filter(Boolean))];
  if (!touched.length) return 'none';
  return touched.sort((a, b) => crates.dependents(b) - crates.dependents(a) || a.localeCompare(b))[0];
}

function commitKind(commits) {
  if (!Array.isArray(commits)) return 'unknown';
  const kinds = new Set(commits.map((s) => /^(\w+)(\([^)]*\))?!?:/.exec(s)?.[1]).filter(Boolean));
  return COMMIT_KINDS.find((k) => kinds.has(k)) || 'other';
}

export function crateGraph(metadata) {
  const root = metadata.workspace_root.replace(/\/$/, '');
  const members = metadata.packages.map((p) => ({
    name: p.name,
    dir: p.manifest_path.slice(root.length + 1).replace(/\/?Cargo\.toml$/, ''),
    deps: p.dependencies.filter((d) => d.path).map((d) => d.name),
  }));
  const names = new Set(members.map((m) => m.name));
  const dependentsOf = new Map(members.map((m) => [m.name, new Set()]));
  for (const m of members) for (const d of m.deps) if (names.has(d)) dependentsOf.get(d).add(m.name);
  const reach = new Map();
  const count = (name) => {
    if (reach.has(name)) return reach.get(name);
    const seen = new Set();
    const stack = [...dependentsOf.get(name)];
    while (stack.length) {
      const next = stack.pop();
      if (seen.has(next)) continue;
      seen.add(next);
      stack.push(...dependentsOf.get(next));
    }
    reach.set(name, seen.size);
    return seen.size;
  };
  const byDepth = members.filter((m) => m.dir).sort((a, b) => b.dir.length - a.dir.length);
  return {
    crateOf: (file) => byDepth.find((m) => file === m.dir || file.startsWith(`${m.dir}/`))?.name ?? null,
    dependents: count,
  };
}

function classTable(rows) {
  const table = {};
  for (const r of rows) {
    for (const [attribute, value] of Object.entries(r.classes)) {
      ((table[attribute] ||= {})[value] ||= []).push(r);
    }
  }
  return Object.fromEntries(
    Object.entries(table).map(([attribute, values]) => [
      attribute,
      Object.fromEntries(
        Object.keys(values)
          .sort()
          .map((value) => [
            value,
            {
              changes: values[value].length,
              lead_time: summarize(known(values[value]).map((r) => r.change.leadTime.ms)),
              rounds: summarize(values[value].filter(landsCode).map((r) => r.rounds.length)),
            },
          ]),
      ),
    ]),
  );
}

function containedSlotRequests(releases, startMs, endMs) {
  const requests = [];
  for (const event of releases) {
    const { at, data } = event;
    if (![data.wait_ms, data.hold_ms].every(nonNegativeMs)) continue;
    const end = Date.parse(at);
    const waitEnd = end - data.hold_ms;
    const start = waitEnd - data.wait_ms;
    if (start >= startMs - 1000 && end <= endMs + 2000) requests.push({ event, start, waitEnd, end, data });
  }
  return requests;
}

function joinedSlotRequests(step, labels, releases) {
  if (!labels?.length) return null;
  const candidates = containedSlotRequests(releases, step.start * 1000, step.end * 1000);
  const requests = [];
  for (const label of labels) {
    const matching = candidates.filter((r) => r.data.label === label);
    if (matching.length !== 1) return null;
    requests.push(matching[0]);
  }
  requests.sort((a, b) => a.start - b.start);
  return overlappingRequests(requests) ? null : requests;
}

function overlappingRequests(requests) {
  return requests.some((r, i) => i > 0 && r.start < requests[i - 1].end);
}

export function laneWaitBreakdown(round, target, { cargo, slotLabels = new Map(), releases = [] }) {
  const { queued, start: targetStart } = round.suites[target] ?? {};
  if (!Number.isFinite(queued) || !Number.isFinite(targetStart) || targetStart < queued) return null;

  const steps = [
    ...(round.codegen_step ? [{ ...round.codegen_step, suite: 'codegen', kind: 'codegen' }] : []),
    ...Object.entries(round.suites)
      .filter(([suite]) => suite !== target && cargo.has(suite))
      .map(([suite, step]) => ({ ...step, suite, kind: 'preceding_run' })),
  ];
  const untimed = steps.some(({ start, end, exit }) =>
    !Number.isFinite(start) && !Number.isFinite(end) && exit != null);
  const intersecting = steps.filter(({ start, end }) => {
    if (Number.isFinite(start) && Number.isFinite(end)) {
      return Math.min(start, end) <= targetStart && Math.max(start, end) >= queued;
    }
    return Number.isFinite(start) ? start <= targetStart : Number.isFinite(end) && end >= queued && end <= targetStart;
  });

  const ranges = intersecting.map((step) => {
    const { start, end, kind } = step;
    if (Number.isFinite(start) && Number.isFinite(end) && end >= start) {
      return { start, end, kind, step };
    }
    if (!Number.isFinite(start) && Number.isFinite(end)) {
      const earlierEnds = intersecting.filter((s) => Number.isFinite(s.end) &&
        (Number.isFinite(s.start) ? s.start <= s.end && s.end <= end : s.end < end));
      const previousEnd = Math.max(queued, ...earlierEnds.map((s) => s.end));
      const kind = earlierEnds.length && Number(step.exit) === 72 ? 'refused_gate' : 'unknown';
      return { start: previousEnd, end, kind, step };
    }
    return { start: Number.isFinite(end) ? end : start, end: Number.isFinite(end) ? start : targetStart, kind: 'unknown', step };
  });
  const boundaries = [...new Set([
    queued, targetStart,
    ...ranges.flatMap(({ start, end }) => [start, end]).filter((t) => t > queued && t < targetStart),
  ])].sort((a, b) => a - b);

  const joins = new Map();
  const parts = [];
  for (let i = 1; i < boundaries.length; i++) {
    const start = boundaries[i - 1];
    const end = boundaries[i];
    const claims = ranges.filter((r) => r.start < end && r.end > start && r.end > r.start);
    const kind = !untimed && claims.length === 0 && ranges.some((r) => r.end === start && r.step.end === start)
      ? 'gate'
      : 'unknown';
    const part = claims.length === 1 ? { ...claims[0], start, end } : { start, end, kind };
    if (part.kind === 'preceding_run') {
      const labels = slotLabels.get(part.step.suite);
      if (!joins.has(part.step)) joins.set(part.step, joinedSlotRequests(part.step, labels, releases));
      const requests = joins.get(part.step);
      part.slot_eligible = Boolean(labels?.length);
      part.slot_wait = requests?.reduce((sum, r) =>
        sum + Math.max(0, Math.min(end * 1000, r.waitEnd) - Math.max(start * 1000, r.start)), 0) ?? null;
      if (part.slot_wait !== null) part.slot_wait /= 1000;
      part.run_rest = part.slot_wait === null ? null : end - start - part.slot_wait;
    }
    parts.push(part);
  }

  const completed = ranges.filter((r) => r.end === r.step.end && r.end >= queued && r.end <= targetStart && r.start <= r.end);
  const latestEnd = Math.max(...completed.map((r) => r.end));
  const latest = completed.filter((r) => r.end === latestEnd);
  const immediate = !untimed && latest.length === 1 && parts.every((p) => p.start < latestEnd || p.kind === 'gate')
    ? { suite: latest[0].step.suite, gap: targetStart - latestEnd }
    : null;
  return { parts, immediate };
}

const LANE_WAIT_KINDS = ['codegen', 'preceding_run', 'gate', 'refused_gate', 'unknown'];

function collectLaneWait(rounds, target, options) {
  const components = Object.fromEntries(LANE_WAIT_KINDS.map((kind) => [kind, []]));
  const predecessors = new Map();
  const immediate = [];
  const slot_join = { joined: 0, eligible: 0 };
  let count = 0;
  for (const round of rounds) {
    const step = round.suites[target];
    if (!finishedStep(step)) continue;
    const breakdown = laneWaitBreakdown(round, target, options);
    if (!breakdown) continue;
    count++;
    const seconds = Object.fromEntries(LANE_WAIT_KINDS.map((kind) => [kind, 0]));
    const runs = new Map();
    for (const part of breakdown.parts) {
      const duration = part.end - part.start;
      seconds[part.kind] += duration;
      if (part.kind !== 'preceding_run') continue;
      const suite = part.step.suite;
      const run = runs.get(suite) ?? { seconds: 0, slot: part.slot_wait === null ? null : 0, eligible: part.slot_eligible };
      run.seconds += duration;
      if (run.slot !== null) run.slot += part.slot_wait;
      runs.set(suite, run);
    }
    for (const kind of LANE_WAIT_KINDS) components[kind].push(seconds[kind]);
    const eligible = [...runs.values()].filter((run) => run.eligible);
    if (eligible.length) {
      slot_join.eligible++;
      if (eligible.every((run) => run.slot !== null)) slot_join.joined++;
    }
    for (const [suite, run] of runs) {
      if (!predecessors.has(suite)) predecessors.set(suite, { runs: [], slots: [], eligible: 0 });
      const samples = predecessors.get(suite);
      samples.runs.push(run.seconds);
      if (run.eligible) samples.eligible++;
      if (run.slot !== null) samples.slots.push(run.slot);
    }
    if (breakdown.immediate) immediate.push(breakdown.immediate);
  }
  if (!count) return null;
  return {
    rounds: count,
    seconds: Object.fromEntries(LANE_WAIT_KINDS.map((kind) => [kind, summarize(components[kind])])),
    by_predecessor: Object.fromEntries([...predecessors].sort(([a], [b]) => a.localeCompare(b)).map(([suite, samples]) => [suite, {
      rounds: samples.runs.length,
      run_s: summarize(samples.runs),
      slot_wait_s: summarize(samples.slots),
      slot_join: { joined: samples.slots.length, eligible: samples.eligible },
    }])),
    immediate_predecessor: {
      counts: countBy(immediate.map((p) => p.suite)),
      gap_s: summarize(immediate.map((p) => p.gap)),
    },
    slot_join,
  };
}

function finishedStep(step) {
  return step?.end != null && step.exit != null && step.exit !== '';
}

function mainCheckCoverage(fullRounds) {
  const by_mode = {};
  let unrecorded = 0;
  for (const { main_check_coverage: decision } of fullRounds) {
    const { mode, reason } = decision ?? {};
    if (typeof reason !== 'string' || !Object.hasOwn(COVERAGE_MODES_BY_REASON, reason) || COVERAGE_MODES_BY_REASON[reason] !== mode) {
      unrecorded++;
      continue;
    }
    const reasons = (by_mode[mode] ??= {});
    reasons[reason] = (reasons[reason] ?? 0) + 1;
  }
  return { by_mode, unrecorded };
}

export function suiteTimings(events, { observedAt, days, cargoSuites, slotLabels }) {
  const until = Date.parse(observedAt);
  const since = until - days * DAY_MS;
  const cargo = new Set(cargoSuites);
  const observed = events.filter((e) => Date.parse(e.at) <= until);
  const fullRounds = dropReemits(observed, LUCIDOS_STAGE_MAP.reemitted)
    .filter((e) => e.type === 'HardenRunCompleted' && Date.parse(e.at) >= since)
    .map((e) => e.data.suites)
    .filter((s) => s && s.round === 'full' && s.suites && typeof s.suites === 'object');
  const rounds = fullRounds
    .map((s) =>
      Object.entries(s.suites)
        .filter(([, v]) => finishedStep(v))
        .map(([suite, v]) => ({ suite, queued: v.queued, start: v.start, end: v.end, failed: !NOT_FAILED_EXITS.has(Number(v.exit)) })),
    )
    .filter((suites) => suites.length);
  const shapes = {};
  for (const suites of rounds) {
    const shape = suites.some((s) => s.suite.startsWith('e2e-touched'))
      ? 'browser leg'
      : suites.some((s) => cargo.has(s.suite))
        ? 'cargo lane'
        : 'no cargo lane';
    const entry = (shapes[shape] ||= { spans: [], failing: 0, failToVerdict: [] });
    const end = Math.max(...suites.map((s) => s.end));
    entry.spans.push(end - Math.min(...suites.map((s) => s.queued)));
    const failed = suites.filter((s) => s.failed);
    if (failed.length) {
      entry.failing++;
      entry.failToVerdict.push(end - Math.min(...failed.map((s) => s.end)));
    }
  }
  const perSuite = {};
  for (const s of rounds.flat()) {
    const entry = (perSuite[s.suite] ||= { runs: [], waits: [], failed: 0 });
    if (s.start != null) {
      entry.runs.push(s.end - s.start);
      if (s.queued != null) entry.waits.push(s.start - s.queued);
    }
    if (s.failed) entry.failed++;
  }
  const releases = observed.filter((e) => e.type === 'BuildSlotReleased');
  const laneWaits = [...cargo].sort().map((suite) => [
    suite, collectLaneWait(fullRounds, suite, { cargo, slotLabels, releases }),
  ]);
  return {
    main_check_coverage: mainCheckCoverage(fullRounds),
    lane_waits: Object.fromEntries(laneWaits.filter(([, wait]) => wait !== null)),
    shapes: Object.fromEntries(
      Object.entries(shapes).map(([shape, e]) => [shape, { span_s: summarize(e.spans), failing: e.failing, first_fail_to_verdict_s: summarize(e.failToVerdict) }]),
    ),
    suites: Object.fromEntries(
      Object.keys(perSuite)
        .sort()
        .map((suite) => [suite, { run_s: summarize(perSuite[suite].runs), wait_s: summarize(perSuite[suite].waits), failed: perSuite[suite].failed }]),
    ),
  };
}

function lastEvent(events, type) {
  return events.findLast((e) => e.type === type);
}
