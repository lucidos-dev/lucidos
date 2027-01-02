import { workspaceSignal } from '../workspaceState';
import { API, json } from '../../api/client/_core';
import { showConfirm, showToast } from '../store';
import { setLoadingIfFresh, toFailed } from '../types';
import type { Loadable, RawCredentialGrant } from '../types';
import { errorDetail } from '../../utils/errorDetail';

export const rawCredentialGrants = workspaceSignal<Loadable<RawCredentialGrant[]>>(() => ({ status: 'not-loaded' }));

export async function loadRawCredentialGrants(): Promise<void> {
  setLoadingIfFresh(rawCredentialGrants);
  try {
    const data = await json<{ grants: RawCredentialGrant[] }>(`${API}/raw-credential-grants`);
    rawCredentialGrants.value = { status: 'loaded', data: data.grants };
  } catch (error) {
    rawCredentialGrants.value = toFailed(error);
  }
}

export function rawGrantSubjectLabel(grant: RawCredentialGrant): string {
  switch (grant.subject.kind) {
    case 'app': return grant.app_name ?? grant.subject.app_id;
  }
}

export async function revokeRawGrant(grant: RawCredentialGrant): Promise<void> {
  const what = rawGrantSubjectLabel(grant);
  const confirmed = await showConfirm(
    `Stop ${what} from reading the plain value of "${grant.label}"?\n\nIt can still call the API through the proxy.`,
    'Revoke',
    { variant: 'default' },
  );
  if (!confirmed) return;
  try {
    await json(`${API}/raw-credential-grants?id=${encodeURIComponent(grant.id)}`, { method: 'DELETE' });
    await loadRawCredentialGrants();
  } catch (error) {
    showToast(`Failed to revoke raw access for "${grant.label}": ${errorDetail(error)}`, 'error');
  }
}
