import { workspaceState } from './workspaceState';
import { removeToast, showToast } from './store';
import { errorDetail } from '../utils/errorDetail';

export const INTERACTIVE_DELIVERY_ERROR_TOAST_KEY = 'interactive-delivery-error';

const activeErrorOwner = workspaceState<symbol | null>(() => null);

export function showInteractiveDeliveryError(
  error: unknown,
  retry: () => void,
  owner: symbol,
): void {
  activeErrorOwner.current = owner;
  showToast(`Interactive request delivery failed: ${errorDetail(error)}`, 'error', {
    key: INTERACTIVE_DELIVERY_ERROR_TOAST_KEY,
    action: { label: 'Retry', onClick: retry },
  });
}

export function clearInteractiveDeliveryError(owner: symbol): void {
  if (activeErrorOwner.current !== owner) return;
  activeErrorOwner.current = null;
  removeToast(INTERACTIVE_DELIVERY_ERROR_TOAST_KEY);
}
