import { describe, expect, expectTypeOf, it } from 'vitest';
import causes from '../../../../../lucidos-events/src/engine/thread_events/cause.rs?raw';
import eventsStore from '../../../../../lucidos-events/src/core/store/mod.rs?raw';
import store from '../../../../../lucidos-store/src/core/store/mod.rs?raw';
import threads from '../../../../../lucidos-store/src/core/store/threads/mod.rs?raw';
import type { AbortCause, CancelCause, MessageOrigin } from '../../../generated/thread-event-wire';
import { memoryRecalledLabel } from '../exchange-render';
import { groupIntoExchanges } from '../exchange-grouping';
import {
  CONTINUATION_AUTO_RECOVERY_REASON,
  CONTINUATION_AUTO_RESUME_AFTER_API_ERROR_REASON,
  CONTINUATION_LANE_MODEL_RETRY_REASON,
  CONTINUATION_AUTO_RESUME_AFTER_SWITCH_REASON,
  CONTINUATION_USER_CLICKED_REASON,
  continuationCause,
  continuationStartedSummary,
  isEngineDownAbort,
  isRedirectCancel,
  isSwitchTeardownAbort,
  responseAbortedSummary,
  type StoredEvent,
  type ThreadSection,
} from '../thread-event-types';
import type { ThreadAggregate, ThreadMeta } from '../thread-meta';
import { handlerBody, stripComments } from '../../__tests__/sourceScan';

const device: MessageOrigin = { kind: 'device', device_id: 'device-a' };
const api: MessageOrigin = { kind: 'api' };

describe('cancellation and continuation semantics', () => {
  it('classifies precisely the cancel causes that Rust treats as redirects', () => {
    const wireNames = Object.fromEntries([...handlerBody(stripComments(causes), 'pub fn as_str(')
      .matchAll(/Self::(\w+)\s*=>\s*"(\w+)"/g)].map(([, variant, wire]) => [variant, wire]));
    const redirects = handlerBody(stripComments(causes), 'pub fn is_redirect(');
    expect(redirects).toMatch(/^\s*matches!\(self,\s*Self::\w+(?:\s*\|\s*Self::\w+)*\)\s*$/);
    const expected = [...redirects.matchAll(/Self::(\w+)/g)].map(([, variant]) => wireNames[variant]).sort();
    const allCauses = {
      user_stop: true, user_action: true, superseded_by_followup: true,
      effort_restart: true, refused: true, hold: true, unknown: true,
    } satisfies Record<CancelCause, true>;
    const wireCauses = Object.keys(allCauses) as CancelCause[];
    expect(wireCauses.slice().sort()).toEqual(Object.values(wireNames).sort());
    expect(wireCauses.filter(isRedirectCancel).sort()).toEqual(expected);
    expect(isRedirectCancel(undefined)).toBe(false);
  });

  const aborts = {
    engine_shutdown: true, safety_net: false, recovery_after_restart: false,
    process_killed: false, stale_settle: false, session_dropped: false,
    snapshot_restored: false, unknown: false,
  } satisfies Record<AbortCause, boolean>;

  it('treats only actual engine shutdown as taking the engine down, independent of authorship', () => {
    for (const cause of Object.keys(aborts) as AbortCause[]) {
      expect(isEngineDownAbort(cause), cause).toBe(aborts[cause]);
    }
    expect(isEngineDownAbort(undefined)).toBe(false);
  });

  it('requires both device authorship and shutdown before saying the turn was paused by a switch', () => {
    for (const actor of [undefined, api, device]) {
      for (const cause of [undefined, ...Object.keys(aborts) as AbortCause[]]) {
        const paused = actor === device && cause === 'engine_shutdown';
        expect(isSwitchTeardownAbort(actor, cause), `${actor?.kind}/${cause}`).toBe(paused);
        expect(responseAbortedSummary(actor, cause) === 'Paused by restart').toBe(paused);
      }
    }
  });

  it.each([
    [CONTINUATION_AUTO_RECOVERY_REASON, 'Resumed after the session stopped responding', 'Stopped responding'],
    [CONTINUATION_AUTO_RESUME_AFTER_API_ERROR_REASON, 'Resumed after the model connection dropped', 'Connection dropped'],
    [CONTINUATION_LANE_MODEL_RETRY_REASON, 'Tried again to reach the AI model', 'Model unreachable'],
  ])('labels %s as a distinct local interruption rather than using the actor fallback', (reason, summary, cause) => {
    for (const actor of [undefined, device]) {
      expect(continuationStartedSummary(reason, actor)).toBe(summary);
      expect(continuationCause(reason, actor)).toBe(cause);
    }
    expect(continuationStartedSummary(CONTINUATION_USER_CLICKED_REASON, device)).toBe('Continued the response');
    expect(continuationStartedSummary(CONTINUATION_AUTO_RESUME_AFTER_SWITCH_REASON, undefined))
      .toBe('Resumed after engine restart');
  });
});

function rustFields(src: string, marker: string): string[] {
  return [...handlerBody(stripComments(src), marker).matchAll(/^\s*pub (\w+):/gm)].map(([, name]) => name);
}

describe('thread projection wire contracts', () => {
  it('exposes section on both projections under the existing wire key', () => {
    const aggregateSource = stripComments(eventsStore);
    const summarySource = stripComments(threads);
    expect(aggregateSource).toMatch(/#\[serde\(rename_all = "camelCase"\)\]\s*pub struct ThreadAggregate\s*\{/);
    expect(rustFields(aggregateSource, 'pub struct ThreadAggregate ')).toContain('section');
    expect(rustFields(summarySource, 'pub struct ThreadSummary ')).toContain('section');
    expectTypeOf<ThreadAggregate['section']>().toEqualTypeOf<ThreadSection>();
    expectTypeOf<ThreadMeta['section']>().toEqualTypeOf<ThreadSection>();
  });

  it('does not ship compose fields in the aggregate that overlays local state', () => {
    const summary = rustFields(threads, 'pub struct ThreadSummary ');
    const aggregate = rustFields(eventsStore, 'pub struct ThreadAggregate ');
    expect(summary).toEqual(expect.arrayContaining(['compose_text', 'compose_images', 'compose_mode']));
    expect(aggregate.filter((field) => field.startsWith('compose_'))).toEqual([]);
    expectTypeOf<Extract<keyof ThreadAggregate, `compose${string}`>>().toBeNever();
  });

  it.each(['WidgetPinned', 'WidgetUnpinned', 'WidgetRestored', 'WidgetHidden'])(
    'ignores the retired snapshot event %s instead of filing it in a turn',
    (type) => {
      const created = '2026-01-01T00:00:00Z';
      const rows = new Map<number, StoredEvent>([[1, { type: 'MessageReceived', text: 'Start', created } as StoredEvent]]);
      const before = groupIntoExchanges(rows);
      rows.set(2, { type, app_id: 'sample-app', created } as unknown as StoredEvent);
      expect(groupIntoExchanges(rows)).toEqual(before);
    },
  );

  it('uses the same recalled-memory labels as session replay', () => {
    const rust = handlerBody(stripComments(store), 'pub fn memory_recalled_label(');
    const forms = [...rust.matchAll(/=>\s*(?:format!\()?"([^"]+)"/g)].map(([, label]) => label);
    expect(forms).toHaveLength(3);
    for (const results of [0, 1, 2, 20]) {
      expect(memoryRecalledLabel(results)).toBe(forms[Math.min(results, 2)].replace('{}', String(results)));
    }
  });
});
