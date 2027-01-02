
import type { Change, LandingLane, LaneStep } from '../../api/client';
import { changes, landingLane, landingLaneCanceling } from '../store';
import { UNTITLED_THREAD } from './activityRows';
import { threadTitle } from './applyProgress';

const LANE_THREAD_FALLBACK_TITLE = 'Lane thread';

export const LANE_STEP_LABEL: Record<LaneStep, string> = {
  resolving: 'Resolving merge conflicts',
  landing: 'Landing',
};

export const LANE_GATHERING_LABEL = 'Waiting for Apply All to queue the rest';
export const LANE_WAITING_FOR_ORIGIN_LABEL = 'Waiting for origin';
export const LANE_WAITING_FOR_MODEL_LABEL = 'Waiting for the AI model';

export interface LaneEntry {
  changeId: string;
  threadId: string | null;
  title: string;
  remote?: true;
}

export interface LaneBatchView {
  batchId: string;
  step: LaneStep;
  laneThread: { threadId: string; title: string };
  members: LaneEntry[];
}

export interface LaneView {
  batch: LaneBatchView | null;
  waiting: LaneEntry[];
  gathering: boolean;
  canceling: boolean;
  waitingForOrigin?: string;
  waitingForModel?: string;
  waitingForLander?: boolean;
  multipleLanders?: boolean;
}

export interface LaneViewInput {
  lane: LandingLane;
  laneCanceling: string | null;
  pending: readonly Change[] | null;
}

export function landingLaneView({ lane, laneCanceling, pending }: LaneViewInput): LaneView {
  const entry = (changeId: string): LaneEntry => {
    const remote = lane.remote_members?.find((member) => member.change_id === changeId);
    if (remote) {
      const title = remote.gateway ? `${remote.title} · ${remote.gateway}` : remote.title;
      return { changeId, threadId: null, title, remote: true };
    }
    const change = pending?.find((c) => c.id === changeId);
    const threadId = change?.thread_id ?? null;
    return { changeId, threadId, title: threadTitle(threadId, change) ?? UNTITLED_THREAD };
  };
  const open = lane.open_batch;
  return {
    batch: open
      ? {
        batchId: open.batch_id,
        step: open.step,
        laneThread: {
          threadId: open.lane_thread_id,
          title: threadTitle(open.lane_thread_id, undefined) ?? LANE_THREAD_FALLBACK_TITLE,
        },
        members: open.members.map(entry),
      }
      : null,
    waiting: lane.waiting.map(entry),
    gathering: lane.gathering,
    canceling: !!open && laneCanceling === open.batch_id,
    ...(lane.setting === 'another-host' ? { waitingForLander: true } : {}),
    ...(lane.waiting_for_origin ? { waitingForOrigin: lane.waiting_for_origin } : {}),
    ...(lane.waiting_for_model ? { waitingForModel: lane.waiting_for_model } : {}),
    ...(lane.multiple_landers ? { multipleLanders: true } : {}),
  };
}

export function liveLandingLaneView(): LaneView {
  const loaded = changes.value;
  return landingLaneView({
    lane: landingLane.value,
    laneCanceling: landingLaneCanceling.value,
    pending: loaded.status === 'loaded' ? loaded.data : null,
  });
}
