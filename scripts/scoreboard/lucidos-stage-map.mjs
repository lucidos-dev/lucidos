import { ENGINE_STAGE_MAP, extendStageMap, toMs } from './stage-rules.mjs';

export const MAIN_CHECK_OUTCOMES = Object.fromEntries(
  ['', 'Factory'].flatMap(prefix => ['Passed', 'Failed'].map(suffix =>
    [prefix + 'MainCheck' + suffix, 'MainCheck' + suffix])),
);

const redMainEvidence = {
  ...Object.fromEntries(Object.keys(MAIN_CHECK_OUTCOMES).map(type => [
    type, MAIN_CHECK_OUTCOMES[type] === 'MainCheckFailed'
      ? ['check_id', 'from_sha', 'to_sha', 'superseded_by_fix']
      : ['check_id', 'from_sha', 'to_sha'],
  ])),
  MainCheckRedClosed: ['check_id'],
  FactoryMainCheckRedClosed: ['check_id'],
};

export const LUCIDOS_STAGE_MAP = extendStageMap(ENGINE_STAGE_MAP, {
  stages: [{ name: 'hardening', after: 'implementing', expected: true }],
  rules: [
    { on: 'HardeningStarted', to: 'hardening' },
    { on: 'HardenRunCompleted', from: ['hardening'], when: (d) => d.verdict === 'fail', to: 'implementing' },
    { on: 'ChangeProposed', from: ['ready-to-land'], when: unhardenedCode, to: 'implementing' },
    { on: 'ChangeProposed', when: unhardenedCode, to: null },
    { on: 'ChangeHardened', to: 'ready-to-land' },
  ],
  reemitted: {
    HardeningStarted: ['head_sha', 'iteration', 'tier'],
    HardenRunCompleted: ['head_sha', 'suites'],
  },
  globalTypes: Object.keys(redMainEvidence),
  observeConditions: observeRedMain,
  evidence: {
    ...redMainEvidence,
    HardeningStarted: ['head_sha', 'iteration', 'tier'],
    HardenRunCompleted: ['head_sha', 'iteration', 'tier', 'verdict', 'failed_phase', 'suites'],
    ChangeProposed: ['hardened'],
    LucidosReleased: ['commits'],
    ChangeHardened: ['change_id'],
  },
});

function unhardenedCode(d) {
  return d.content !== 'plan-only' && d.hardened !== true;
}

export function mainCheckVerdicts(events) {
  const seen = new Set();
  return events.filter(event => {
    if (!Object.hasOwn(MAIN_CHECK_OUTCOMES, event.type)) return false;
    const id = event.data.check_id;
    if (!id || seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

function observeRedMain(events, now) {
  const verdicts = new Set(mainCheckVerdicts(events));
  const intervals = [];
  let red = null;
  for (const event of events) {
    const at = toMs(event.at);
    if (at > now) continue;
    const id = event.data.check_id;
    if (verdicts.has(event) && MAIN_CHECK_OUTCOMES[event.type] === 'MainCheckFailed') {
      if (!event.data.superseded_by_fix) {
        red = {
          id,
          start: red?.start ?? at,
          from_sha: red?.from_sha ?? event.data.from_sha ?? null,
          to_sha: event.data.to_sha ?? red?.to_sha ?? null,
        };
      }
    } else if (red && (verdicts.has(event) ||
      (Object.hasOwn(redMainEvidence, event.type) && !Object.hasOwn(MAIN_CHECK_OUTCOMES, event.type) && id === red.id))) {
      intervals.push({
        start: red.start,
        end: at,
        ...(red.from_sha && { from_sha: red.from_sha }),
        ...(red.to_sha && { to_sha: red.to_sha }),
      });
      red = null;
    }
  }
  if (red) {
    intervals.push({
      start: red.start,
      end: now,
      censored: true,
      ...(red.from_sha && { from_sha: red.from_sha }),
      ...(red.to_sha && { to_sha: red.to_sha }),
    });
  }
  return change => {
    const windows = [];
    for (const [index, visit] of change.visits.entries()) {
      if (!['ready-to-land', 'landing'].includes(visit.stage) || visit.end == null) continue;
      const previous = windows.at(-1);
      if (previous?.index === index - 1 && previous.end === visit.start) {
        Object.assign(previous, { index, end: visit.end, censored: visit.censored });
      } else {
        windows.push({ index, start: visit.start, end: visit.end, censored: visit.censored });
      }
    }
    return windows.flatMap(window => intervals.flatMap(interval => {
      const start = Math.max(window.start, interval.start);
      const end = Math.min(window.end, interval.end);
      const censored = window.censored && interval.censored;
      return start < end || (start === end && censored)
        ? [{
          kind: 'red-main',
          start,
          end,
          ...(interval.from_sha && { from_sha: interval.from_sha }),
          ...(interval.to_sha && { to_sha: interval.to_sha }),
          ...(censored && { censored: true }),
        }]
        : [];
    }));
  };
}
