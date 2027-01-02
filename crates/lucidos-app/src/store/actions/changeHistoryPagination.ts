import { fetchChanges } from '../../api/client';
import { errorDetail } from '../../utils/errorDetail';
import { appliedChanges, changesHasMore, changesLoadingMore, showToast } from '../store';

const MAX_CHANGES_PAGE_RETRIES = 3;

export async function loadMoreChanges(): Promise<void> {
  if (changesLoadingMore.value || !changesHasMore.value) return;

  changesLoadingMore.value = true;
  try {
    for (let attempt = 0; attempt < MAX_CHANGES_PAGE_RETRIES; attempt++) {
      const base = appliedChanges.value;
      if (base.status !== 'loaded' || base.data.length === 0) return;
      const resolvedAt = base.data[base.data.length - 1].resolved_at;
      if (!resolvedAt) return;
      const beforeTs = new Date(resolvedAt).getTime() / 1000;

      const data = await fetchChanges({ limit: 15, before: beforeTs });

      const after = appliedChanges.value;
      if (after.status !== 'loaded') return;
      if (after !== base) continue;
      const seen = new Set(after.data.map((c) => c.id));
      const fresh = (data.applied || []).filter((c) => !seen.has(c.id));
      appliedChanges.value = { status: 'loaded', data: [...after.data, ...fresh] };
      changesHasMore.value = data.has_more_applied;
      return;
    }
  } catch (e) {
    showToast(`Failed to load more changes: ${errorDetail(e)}`, 'error');
  } finally {
    changesLoadingMore.value = false;
  }
}
