import { workspaceSignal, workspaceState } from '../workspaceState';
import { clearSpendCapHold, getSpendCapHolds, type SpendCapHold } from '../../api/client/spendCapHolds';
import { failedIfFresh, setLoadingIfFresh, type Loadable } from '../types';
import { loadSlice, type SliceOf } from '../bootstrapSliceLoads';
import { showToast } from '../store';
import { createFailureCounter } from '../../utils/failureCounter';
import { errorDetail } from '../../utils/errorDetail';

export const spendCapHolds = workspaceSignal<Loadable<SpendCapHold[]>>(() => ({ status: 'not-loaded' }));
const sequence = workspaceState(() => 0);
const failures = workspaceState(() => createFailureCounter(3, () => showToast('Could not refresh provider spend-cap status.', 'error')));

export const spendCapHoldsSlice: SliceOf<'spend_cap_holds', number> = {
  begin: () => {
    const current = ++sequence.current;
    setLoadingIfFresh(spendCapHolds);
    return current;
  },
  apply: (holds, current) => {
    if (current !== sequence.current) return;
    failures.current.recordSuccess();
    spendCapHolds.value = { status: 'loaded', data: holds };
  },
  fail: (error, current) => {
    if (current !== sequence.current) return;
    console.warn('[spend-cap] Status refresh failed', error);
    failures.current.recordFailure();
    spendCapHolds.value = failedIfFresh(spendCapHolds.value, error);
  },
};

export function loadSpendCapHolds(): Promise<void> {
  return loadSlice('spend_cap_holds', spendCapHoldsSlice, () => getSpendCapHolds());
}

export async function trySpendCapNow(provider: string): Promise<void> {
  try {
    await clearSpendCapHold(provider);
    await loadSpendCapHolds();
  } catch (error) {
    showToast(`Could not clear the spend-cap hold: ${errorDetail(error)}`, 'error');
  }
}
