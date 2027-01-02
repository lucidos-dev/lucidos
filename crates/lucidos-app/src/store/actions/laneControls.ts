
import { cancelLaneBatch as apiCancelLaneBatch, removeFromLandingLane as apiRemoveFromLandingLane } from '../../api/client/landingLane';
import { landingLaneCanceling, showToast } from '../store';
import { errorDetail } from '../../utils/errorDetail';

export async function removeFromLandingLane(changeId: string): Promise<void> {
  try {
    await apiRemoveFromLandingLane(changeId);
  } catch (e) {
    showToast(errorDetail(e) || 'Failed to remove the change from the landing lane', 'error');
  }
}

export async function cancelLaneBatch(batchId: string): Promise<void> {
  landingLaneCanceling.value = batchId;
  try {
    await apiCancelLaneBatch(batchId);
  } catch (e) {
    landingLaneCanceling.value = null;
    showToast(errorDetail(e) || 'Failed to cancel the lane batch', 'error');
  }
}
