import type { RawCredentialGrant, RawGrantTarget } from '../../store/types';
import {
  rawCredentialGrants, rawGrantSubjectLabel, revokeRawGrant,
} from '../../store/actions/rawCredentialGrants';

interface Props {
  target: RawGrantTarget;
  label: string;
}

function grantsFor(grants: RawCredentialGrant[], target: RawGrantTarget): RawCredentialGrant[] {
  return grants.filter((grant) =>
    target.kind === 'credential'
      ? grant.target.kind === 'credential' && grant.target.credential_id === target.credential_id
      : grant.target.kind === 'oauth' && grant.target.provider === target.provider,
  );
}

export function RawAccessList({ target }: Props) {
  const loadable = rawCredentialGrants.value;
  if (loadable.status !== 'loaded') return null;
  const grants = grantsFor(loadable.data, target);
  if (grants.length === 0) return null;

  return (
    <div class="raw-access">
      <div class="raw-access-title">Raw access</div>
      {grants.map((grant) => (
        <div class="raw-access-grant" key={grant.id}>
          <span class="raw-access-path">{rawGrantSubjectLabel(grant)}</span>
          <span class="list-row-type">Granted</span>
          <button class="action-btn action-btn-danger raw-access-revoke" onClick={() => void revokeRawGrant(grant)}>
            Revoke
          </button>
        </div>
      ))}
    </div>
  );
}
