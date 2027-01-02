import { workspaceMap, workspaceState } from './workspaceState';
import type { BootstrapSliceBody, BootstrapSliceKey } from '../api/client/bootstrap';


export interface BootstrapSlice<Body, Ctx = void> {
  begin(): Ctx;
  apply(body: Body, ctx: Ctx): undefined;
  fail(error: unknown, ctx: Ctx): void;
  abandon?(ctx: Ctx): void;
}

export type SliceOf<Key extends BootstrapSliceKey, Ctx = void> = BootstrapSlice<BootstrapSliceBody<Key>, Ctx>;

const starts = workspaceMap<BootstrapSliceKey, number>();
const applied = workspaceMap<BootstrapSliceKey, number>();
const outstanding = workspaceMap<BootstrapSliceKey, Set<number>>();
const joinable = workspaceState<Promise<void> | null>(() => null);

export type SliceOutcome = { ok: true } | { ok: false; error: unknown };
const lastOutcomes = workspaceMap<BootstrapSliceKey, SliceOutcome>();
const outcomeGenerations = workspaceMap<BootstrapSliceKey, number>();
const streamRevisions = workspaceMap<BootstrapSliceKey, number>();

export function sliceStreamRevision(key: BootstrapSliceKey): number {
  return streamRevisions.get(key) ?? 0;
}

export function noteSliceStreamUpdate(key: BootstrapSliceKey): void {
  streamRevisions.set(key, sliceStreamRevision(key) + 1);
}

function recordOutcome(key: BootstrapSliceKey, outcome: SliceOutcome): void {
  lastOutcomes.set(key, outcome);
  outcomeGenerations.set(key, (outcomeGenerations.get(key) ?? 0) + 1);
}

export function hasOutstandingSliceRead(key: BootstrapSliceKey): boolean {
  return (outstanding.get(key)?.size ?? 0) > 0;
}

export function sliceOutcomeGeneration(key: BootstrapSliceKey): number {
  return outcomeGenerations.get(key) ?? 0;
}

export function sliceFailedSince(key: BootstrapSliceKey, generation: number): boolean {
  const outcome = lastOutcomes.get(key);
  return Boolean(outcome && !outcome.ok && (outcomeGenerations.get(key) ?? 0) > generation);
}

export async function requireSliceRefresh(
  key: BootstrapSliceKey,
  load: () => Promise<void>,
): Promise<void> {
  const before = outcomeGenerations.get(key) ?? 0;
  await load();
  const outcome = lastOutcomes.get(key);
  if (outcome && !outcome.ok && (outcomeGenerations.get(key) ?? 0) > before) {
    throw outcome.error;
  }
}

export function sliceLoadStarts(key: BootstrapSliceKey): number {
  return starts.get(key) ?? 0;
}

export type SliceLanding<Body> = { body: Body } | { error: unknown };

export function beginSliceRead(key: BootstrapSliceKey): number {
  const start = countSliceStart(key);
  trackSliceRead(key, start);
  return start;
}

export function beginSliceLoad(key: BootstrapSliceKey): Promise<void> | number {
  return joinable.current ?? beginSliceRead(key);
}

function trackSliceRead(key: BootstrapSliceKey, start: number): void {
  const reads = outstanding.get(key) ?? new Set<number>();
  reads.add(start);
  outstanding.set(key, reads);
}

export function releaseSliceRead<Ctx>(key: BootstrapSliceKey, start: number, slice: BootstrapSlice<unknown, Ctx>, ctx: Ctx): void {
  outstanding.get(key)?.delete(start);
  slice.abandon?.(ctx);
}

export function failUnsentSliceRead<Ctx>(key: BootstrapSliceKey, slice: BootstrapSlice<unknown, Ctx>, ctx: Ctx, error: unknown): void {
  if (outstanding.get(key)?.size) slice.abandon?.(ctx);
  else {
    recordOutcome(key, { ok: false, error });
    slice.fail(error, ctx);
  }
}

function newerReadSettles(key: BootstrapSliceKey, start: number): boolean {
  if ((applied.get(key) ?? 0) > start) return true;
  for (const out of outstanding.get(key) ?? []) if (out > start) return true;
  return false;
}

export function settleSliceRead<Key extends BootstrapSliceKey, Body, Ctx>(
  key: Key,
  start: number,
  slice: BootstrapSlice<Body, Ctx>,
  ctx: Ctx,
  landed: SliceLanding<Body>,
): void {
  outstanding.get(key)?.delete(start);
  if ('error' in landed) {
    if (newerReadSettles(key, start)) slice.abandon?.(ctx);
    else {
      recordOutcome(key, { ok: false, error: landed.error });
      slice.fail(landed.error, ctx);
    }
    return;
  }
  if (start <= (applied.get(key) ?? 0)) {
    slice.abandon?.(ctx);
    return;
  }
  try {
    const result: unknown = slice.apply(landed.body, ctx);
    if (typeof (result as PromiseLike<unknown> | null | undefined)?.then === 'function') {
      throw new TypeError('Bootstrap slice apply must be synchronous');
    }
    applied.set(key, Math.max(start, applied.get(key) ?? 0));
    recordOutcome(key, { ok: true });
  } catch (error) {
    if (newerReadSettles(key, start)) slice.abandon?.(ctx);
    else {
      recordOutcome(key, { ok: false, error });
      slice.fail(error, ctx);
    }
  }
}

function countSliceStart(key: BootstrapSliceKey): number {
  const count = sliceLoadStarts(key) + 1;
  starts.set(key, count);
  return count;
}

export function startSliceLoad(key: BootstrapSliceKey): Promise<void> | null {
  if (joinable.current) return joinable.current;
  countSliceStart(key);
  return null;
}

export function isJoiningSliceLoads(): boolean {
  return joinable.current !== null;
}

export function joinSliceLoadsDuring(bootstrap: Promise<void>, section: () => void): void {
  const previous = joinable.current;
  joinable.current = bootstrap;
  try {
    section();
  } finally {
    joinable.current = previous;
  }
}

export function loadSlice<Key extends BootstrapSliceKey, Ctx>(
  key: Key,
  slice: SliceOf<Key, Ctx>,
  read: () => Promise<BootstrapSliceBody<Key>>,
): Promise<void> {
  return startSliceLoad(key) ?? readSlice(key, slice, read);
}

export function sharedSliceLoader<Key extends BootstrapSliceKey, Ctx>(
  key: Key,
  slice: SliceOf<Key, Ctx>,
  read: () => Promise<BootstrapSliceBody<Key>>,
): { load(): Promise<void>; inFlight(): Promise<void> | null } {
  const inFlight = workspaceState<Promise<void> | null>(() => null);
  return {
    load() {
      if (inFlight.current) return inFlight.current;
      const joined = startSliceLoad(key);
      if (joined) return joined;
      let landed = false;
      let load: Promise<void> | undefined;
      load = readSlice(key, slice, async () => {
        try {
          return await read();
        } finally {
          landed = true;
          if (inFlight.current === load) inFlight.current = null;
        }
      });
      if (landed) return load;
      inFlight.current = load;
      load.catch(() => { if (inFlight.current === load) inFlight.current = null; });
      return load;
    },
    inFlight: () => inFlight.current,
  };
}

export async function readSlice<Key extends BootstrapSliceKey, Ctx>(
  key: Key,
  slice: SliceOf<Key, Ctx>,
  read: () => Promise<BootstrapSliceBody<Key>>,
): Promise<void> {
  const start = sliceLoadStarts(key);
  const ctx = slice.begin();
  trackSliceRead(key, start);
  let landed: SliceLanding<BootstrapSliceBody<Key>>;
  try {
    landed = { body: await read() };
  } catch (error) {
    landed = { error };
  }
  return settleSliceRead(key, start, slice, ctx, landed);
}
