import { spendCapResetTime } from '../../utils/spendCap';
import { useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import {
  NO_BACKFILL_PROGRESS,
  backfillDetail,
  backfillPercent,
  continueTreeBackfill,
  continueTreeBackfillUncapped,
  treeBackfill,
} from '../../store/actions/treeBackfill';
import { displayModelName } from '../../store/thread-events/exchange';
import { formatBackfillSpend, usd } from './treeBackfillFormat';

const RETRYING = 'A summary failed, retrying.';

export function TreeBackfillStatus({ onPickModel, onSwitchToClassic }: {
  onPickModel: () => void;
  onSwitchToClassic: () => void;
}) {
  const [continuedFrom, setContinuedFrom] = useState<number | null>(null);
  const [allowing, setAllowing] = useState(false);
  const loadable = treeBackfill.value;
  const state = loadable.status === 'loaded' ? loadable.data : null;
  const progress = state?.state === 'running' ? state.progress : state?.state === 'off' ? NO_BACKFILL_PROGRESS : null;
  const ready = state?.state === 'ready';
  const filling = state?.state === 'ready' && state.filling && state.filling.done < state.filling.total
    ? state.filling
    : null;
  const counted = filling ?? progress;
  const percent = filling ? backfillPercent(filling) : ready ? 100 : progress ? backfillPercent(progress) : 0;
  const held = counted?.held && counted.cap_usd !== null ? { cap: counted.cap_usd, next: counted.next_cap_usd } : null;
  const unpriced = !held && counted?.unpriced_model && counted.cap_usd !== null
    ? { model: counted.unpriced_model, cap: counted.cap_usd }
    : null;
  const liveProgress = counted ?? (state?.state === 'ready' ? state.filling : null);
  const failingModel = liveProgress?.failing_model ?? null;
  const spendCapHeldUntil = liveProgress?.spend_cap_held_until ?? null;
  const working = counted !== null && counted.total > 0 && !counted.waiting_for_model && !held && !unpriced && !failingModel && !spendCapHeldUntil;
  const spend = counted ? formatBackfillSpend(counted) : null;

  let label: ComponentChildren = null;
  if (loadable.status === 'failed') {
    label = <span class="error-text">Could not read the progress: {loadable.error}</span>;
  } else if (spendCapHeldUntil) {
    label = liveProgress?.spend_cap_resets_at
      ? <>Waiting for the spend cap to reset at {spendCapResetTime(liveProgress.spend_cap_resets_at)}.</>
      : <>Waiting for the spend cap to reset. Reset time not supplied.</>;
  } else if (held) {
    label = (
      <>
        Paused at the {usd(held.cap)} spending cap.{' '}
        {held.next !== null && (
          <>
            <button
              type="button"
              class="accent-link"
              disabled={continuedFrom === held.cap}
              onClick={() => {
                setContinuedFrom(held.cap);
                void continueTreeBackfill(held.cap).then((took) => {
                  if (!took) setContinuedFrom(null);
                });
              }}
            >
              Continue to {usd(held.next)}
            </button>{' '}
            or{' '}
          </>
        )}
        <button type="button" class="accent-link" onClick={onSwitchToClassic}>Switch to Classic</button>
      </>
    );
  } else if (unpriced) {
    label = (
      <>
        Paused: Lucidos has no built-in price for {displayModelName(unpriced.model)}, so the {usd(unpriced.cap)} cap cannot count it.{' '}
        <button type="button" class="accent-link" onClick={onPickModel}>Pick another model</button>,{' '}
        <button
          type="button"
          class="accent-link"
          disabled={allowing}
          onClick={() => {
            setAllowing(true);
            void continueTreeBackfillUncapped(unpriced.model).then(() => setAllowing(false));
          }}
        >
          continue without a cap
        </button>{' '}
        or{' '}
        <button type="button" class="accent-link" onClick={onSwitchToClassic}>switch to Classic</button>.
      </>
    );
  } else if (failingModel) {
    label = (
      <>
        {ready ? 'Ready. ' : ''}{displayModelName(failingModel)} is not answering, retrying:{' '}
        <button type="button" class="accent-link" onClick={onPickModel}>pick another model</button>
      </>
    );
  } else if (filling?.waiting_for_model) {
    label = (
      <>
        Ready. Older threads wait for a background model.{' '}
        <button type="button" class="accent-link" onClick={onPickModel}>Pick one</button>
      </>
    );
  } else if (filling) {
    label = `Ready. Filling in older threads, ${percent}%${filling.retrying ? `. ${RETRYING}` : ''}`;
  } else if (ready) {
    label = 'Ready';
  } else if (progress?.waiting_for_model) {
    label = (
      <>
        Waiting for a background model.{' '}
        <button type="button" class="accent-link" onClick={onPickModel}>Pick one</button>
      </>
    );
  } else if (progress && progress.total === 0) {
    label = 'Starting…';
  } else if (progress) {
    label = `Building memory, ${percent}%${progress.retrying ? `. ${RETRYING}` : ''}`;
  }

  return (
    <div
      class="settings-row memory-tree-status"
      data-role="tree-backfill"
      data-state={held || unpriced ? 'held' : ready ? 'ready' : progress ? 'running' : loadable.status}
      data-working={working ? '' : undefined}
    >
      <span class="settings-row-label">Tree memory</span>
      <div class="memory-tree-progress">
        <div
          class="progress-bar"
          role="progressbar"
          aria-label="Tree memory"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
        >
          <div class="progress-bar-fill" style={{ width: `${percent}%` }} />
        </div>
        <span class="progress-label">{label}</span>
        {working && <span class="progress-label memory-tree-detail">{backfillDetail(counted)}</span>}
        {spend && <span class="progress-label memory-tree-detail" data-role="tree-backfill-spend">{spend}</span>}
      </div>
    </div>
  );
}
