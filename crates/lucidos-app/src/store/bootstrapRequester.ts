import { inRun } from './workspaceRun';
import { ApiError } from '../api/client/_core';
import { trackAdmittedRead } from '../utils/admittedRead';
import { restoreAdmissionReady, waitForRestoreAdmission } from '../utils/restoreAdmission';
import {
  fetchBootstrap,
  type BootstrapRead, type BootstrapSliceBody, type BootstrapSliceKey, type BootstrapSnapshot, type SliceResult,
} from '../api/client/bootstrap';
import {
  beginSliceRead, failUnsentSliceRead, joinSliceLoadsDuring, releaseSliceRead, settleSliceRead, sliceFailedSince, sliceLoadStarts, sliceOutcomeGeneration, type BootstrapSlice, type SliceLanding,
} from './bootstrapSliceLoads';

export interface BootstrapSliceEntry<Body> {
  slice: BootstrapSlice<Body, unknown>;
  load: () => Promise<void>;
  after?: BootstrapSliceKey;
}

export type BootstrapSliceTable = { [Key in BootstrapSliceKey]: BootstrapSliceEntry<BootstrapSliceBody<Key>> };

export function sliceEntry<Body, Ctx>(
  slice: BootstrapSlice<Body, Ctx>,
  load: () => Promise<void>,
  after?: BootstrapSliceKey,
): BootstrapSliceEntry<Body> {
  return { slice: slice as BootstrapSlice<Body, unknown>, load, after };
}

export interface BootstrapRequestOptions {
  gapRepair?: () => void;
  forAdmissionEpoch?: number;
}

interface StartedSlice {
  key: BootstrapSliceKey;
  entry: BootstrapSliceEntry<unknown>;
  ctx: unknown;
  startsAtRequest: number;
}

function landingOf(result: SliceResult<unknown>): SliceLanding<unknown> {
  try {
    return 'error' in result
      ? { error: new ApiError(result.error.http_code, result.error.message) }
      : { body: result.data };
  } catch (error) {
    return { error };
  }
}

export function createBootstrapRequester(
  slices: BootstrapSliceTable,
  read: (etag: string | null) => Promise<BootstrapRead> = fetchBootstrap,
) {
  let held: { snapshot: BootstrapSnapshot; etag: string | null } | null = null;
  let inFlight: Promise<void> | null = null;
  let askAgain = false;
  let heldFrames: Array<() => void> = [];
  const admittedRead = trackAdmittedRead();

  function startSlices(): StartedSlice[] {
    const begun: Omit<StartedSlice, 'startsAtRequest'>[] = [];
    try {
      for (const key of Object.keys(slices) as BootstrapSliceKey[]) {
        const entry = slices[key] as BootstrapSliceEntry<unknown>;
        begun.push({ key, entry, ctx: entry.slice.begin() });
      }
    } catch (error) {
      for (const { key, entry, ctx } of begun) failUnsentSliceRead(key, entry.slice, ctx, error);
      throw error;
    }
    return begun.map((slice) => ({ ...slice, startsAtRequest: beginSliceRead(slice.key) }));
  }

  async function applySnapshot(snapshot: BootstrapSnapshot, started: StartedSlice[]): Promise<void> {
    const missing: StartedSlice[] = [];
    await Promise.all(started.map(async (slice) => {
      const { key, entry, ctx, startsAtRequest } = slice;
      const result = snapshot[key] as SliceResult<unknown> | undefined;
      if (!result) {
        missing.push(slice);
        return;
      }
      settleSliceRead(key, startsAtRequest, entry.slice, ctx, landingOf(result));
    }));
    await loadNarrowly(missing.filter(({ key, entry, ctx, startsAtRequest }) => {
      const newest = sliceLoadStarts(key) === startsAtRequest;
      if (!newest) releaseSliceRead(key, startsAtRequest, entry.slice, ctx);
      return newest;
    }));
  }

  async function loadNarrowly(started: StartedSlice[]): Promise<void> {
    const loads = new Map<BootstrapSliceKey, Promise<void>>();
    for (const { key, entry, ctx, startsAtRequest } of started) {
      releaseSliceRead(key, startsAtRequest, entry.slice, ctx);
      const load = async () => entry.load();
      const earlier = entry.after === undefined ? undefined : loads.get(entry.after);
      loads.set(key, earlier ? earlier.then(load, load) : load());
    }
    const rejected = (await Promise.allSettled(loads.values())).find((load) => load.status === 'rejected');
    if (rejected) throw rejected.reason;
  }

  async function failAll(started: StartedSlice[], error: unknown): Promise<void> {
    await Promise.all(started.map(async ({ key, entry, ctx, startsAtRequest }) => {
      settleSliceRead(key, startsAtRequest, entry.slice, ctx, { error });
    }));
  }

  async function pass(): Promise<void> {
    const started = startSlices();
    const outcomesBefore = started.map(({ key }) => [key, sliceOutcomeGeneration(key)] as const);
    let success = false;
    try {
      let answer: BootstrapRead;
      try {
        while (!restoreAdmissionReady()) {
          admittedRead.markWaiting();
          await inRun(waitForRestoreAdmission());
        }
        admittedRead.start();
        answer = await read(held?.etag ?? null);
      } catch (error) {
        await failAll(started, error);
        return;
      }
      if (answer.kind === 'route-missing') {
        await loadNarrowly(started);
      } else {
        const snapshot = answer.kind === 'snapshot' ? answer.snapshot : held?.snapshot;
        if (!snapshot) {
          await failAll(started, new Error('The bootstrap answered "not modified" before any snapshot'));
          return;
        }
        await applySnapshot(snapshot, started);
        const allOk = outcomesBefore.every(([key, before]) => !sliceFailedSince(key, before));
        if (answer.kind === 'snapshot' && allOk) held = { snapshot: answer.snapshot, etag: answer.etag };
        success = allOk;
        return;
      }
      success = outcomesBefore.every(([key, before]) => !sliceFailedSince(key, before));
    } finally {
      if (admittedRead.finish(success)) askAgain = true;
    }
  }

  function releaseHeldFrames(): void {
    const frames = heldFrames;
    heldFrames = [];
    for (const apply of frames) {
      try {
        apply();
      } catch (error) {
        queueMicrotask(() => { throw error; });
      }
    }
  }

  async function run(): Promise<void> {
    try {
      let rejection: { error: unknown } | null;
      do {
        askAgain = false;
        rejection = null;
        try {
          await pass();
        } catch (error) {
          rejection = { error };
        } finally {
          releaseHeldFrames();
        }
      } while (askAgain);
      if (rejection) throw rejection.error;
    } finally {
      inFlight = null;
    }
  }

  return {
    requestBootstrap(options: BootstrapRequestOptions = {}): Promise<void> {
      if (admittedRead.needsRefresh(options.forAdmissionEpoch)) {
        if (inFlight) askAgain = true;
        else inFlight = run();
      }
      const bootstrap = inFlight ?? Promise.resolve();
      if (options.gapRepair) joinSliceLoadsDuring(bootstrap, options.gapRepair);
      return bootstrap;
    },

    holdGlobalFrame(apply: () => void): void {
      if (inFlight) heldFrames.push(apply);
      else apply();
    },
  };
}
