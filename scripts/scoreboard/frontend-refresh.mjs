import { coveringBuild, matchesActivatedBuild, toMs } from './stage-rules.mjs';
import { countBy, summarize } from './statistics.mjs';

export const SERVED_PROOF = 'ServedFrontendCommitChanged';
export const ACTIVATION_PROOF = 'EngineVersionActivated';
export const ACTIVATION_INTERVALS = ['apply_to_covering_build', 'covering_to_activated_build', 'after_activated_build'];

export function frontendRefreshBreakdown(rows, changes, events) {
  const builds = events.filter((e) => e.thread == null && e.type === 'EngineBuildCompleted' &&
    e.data.outcome === 'succeeded').sort((a, b) => a.seq - b.seq);
  const activations = new Map(events.filter((e) => e.thread == null && e.type === ACTIVATION_PROOF).map((e) => [e.seq, e]));
  const repositories = new Map();
  for (const change of changes) {
    if (!change.repo) continue;
    if (!repositories.has(change.repo)) repositories.set(change.repo, { landings: [], engine: [] });
    const { landings, engine } = repositories.get(change.repo);
    landings.push(change.applied);
    if (change.engineBuild) engine.push(change);
  }

  const records = rows.filter((r) => r.scope === 'frontend').map(({ change }) => {
    const { thread, changeId: change_id, liveProof: proof, landedAt, liveAt } = change;
    const record = { thread, change_id, proof, apply_to_live_ms: liveAt == null ? null : liveAt - landedAt, reasons: [] };
    if (!proof) record.reasons.push(change.leadTime.unknown === 'live-unproven' ? 'live-unproven' : 'not-live');
    if (proof?.type === ACTIVATION_PROOF) {
      Object.assign(record, measureActivation(change, activations.get(proof.seq), builds, repositories.get(change.repo)));
    }
    return record;
  });
  const paths = {};
  for (const type of [SERVED_PROOF, ACTIVATION_PROOF]) {
    const measured = records.filter((r) => r.proof?.type === type);
    const groups = Object.values(countBy(measured.map((r) => r.proof.seq)));
    paths[type] = {
      apply_to_live: summarize(measured.map((r) => r.apply_to_live_ms)),
      proof_events: groups.length,
      largest_shared_group: groups.reduce((max, n) => Math.max(max, n), 0),
      unknown: countBy(measured.flatMap((r) => r.reasons)),
    };
  }
  const activated = records.filter((r) => r.proof?.type === ACTIVATION_PROOF);
  return {
    paths,
    unknown: countBy(records.filter((r) => !r.proof).flatMap((r) => r.reasons)),
    activation: {
      intervals: Object.fromEntries(ACTIVATION_INTERVALS.map((key) => [key, summarize(activated.map((r) => r.intervals_ms[key]))])),
      successful_builds_between: summarize(activated.map((r) => r.successful_builds_between)),
      with_covering_build: activated.filter((r) => r.covering_build_seq != null).length,
      with_activated_build: activated.filter((r) => r.activated_build_seq != null).length,
      engine_change_pending_at_apply: activated.filter((r) => r.engine_change_pending_at_apply === true).length,
      pending_status_known: activated.filter((r) => r.engine_change_pending_at_apply != null).length,
    },
    records,
  };
}

function measureActivation(change, activation, builds, repository) {
  const { applied, landedAt, liveAt } = change;
  const covering = coveringBuild(applied, builds, repository?.landings ?? [], activation.seq);
  const activated = builds.findLast((build) => build.seq < activation.seq && matchesActivatedBuild(activation, build));
  const reasons = new Set();
  if (!covering) reasons.add('no-covering-build');
  if (!activated) reasons.add('no-activated-build');
  const completion = (build) => {
    if (!build) return null;
    if (!Number.isFinite(build.data.duration_ms) || build.data.duration_ms < 0) {
      reasons.add('no-build-duration');
      return null;
    }
    return toMs(build.at);
  };
  const coveringAt = completion(covering);
  const activatedAt = completion(activated);
  const beforeApply = activated && (activated.seq < applied.seq || toMs(activated.at) < landedAt);
  if (beforeApply) reasons.add('activated-build-before-apply');
  const outOfOrder = !beforeApply && covering && activated && activated.seq < covering.seq;
  if (outOfOrder) reasons.add('activated-build-before-covering-build');
  const elapsed = (from, to) => {
    if (from == null || to == null) return null;
    if (to >= from) return to - from;
    reasons.add('invalid-build-window');
    return null;
  };
  const intervals_ms = {
    apply_to_covering_build: beforeApply ? null : elapsed(landedAt, coveringAt),
    covering_to_activated_build: beforeApply || outOfOrder ? null : elapsed(coveringAt, activatedAt),
    after_activated_build: beforeApply ? null : elapsed(activatedAt, liveAt),
  };
  return {
    covering_build_seq: covering?.seq ?? null,
    activated_build_seq: activated?.seq ?? null,
    intervals_ms,
    successful_builds_between: intervals_ms.covering_to_activated_build == null ? null
      : builds.filter((b) => b.seq > covering.seq && b.seq < activated.seq).length,
    engine_change_pending_at_apply: repository?.engine.some((engine) =>
      engine.applied.seq < applied.seq && !revertedBefore(engine, applied.seq) &&
      (engine.liveProof == null || engine.liveProof.seq > applied.seq)) ?? null,
    reasons: [...reasons],
  };
}

function revertedBefore(change, seq) {
  return change.events.some((e) => e.type === 'ChangeReverted' && e.seq > change.applied.seq && e.seq < seq);
}
