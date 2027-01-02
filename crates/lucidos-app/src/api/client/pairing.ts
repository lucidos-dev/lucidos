
import { AWAITING_OWNER, isAwaitingOwner, untilOwnerAllows, type AwaitingOwner } from './awaitingOwner';
import { gatewayErrorReason } from './gatewayError';
import { GATEWAY_AUTH } from './pairingSession';
import { isTauri } from '../../utils/platform';
import { invoke, rememberDesktopPairing } from '../../utils/tauri';
import { isPairingSecret } from '../../utils/pairingCodeSeed';
import { ApprovalAttestationCancelled } from '../../store/approvalPrompt';
import type { SessionApprovalKey } from '../../store/approvalKey';
import { pageFetch, pageWait } from '../../store/workspaceRun';

const loadApprovalKey = () => pageWait(import('../../store/approvalKey'));
const loadSha256 = () => pageWait(import('../../utils/hmacSha256'));

const DESKTOP_DEVICE_LABEL = 'Lucidos desktop';

export interface PairingCode {
  code: string;
  expires_in_secs: number;
  pair_url?: string;
  qr_svg?: string;
  unsigned: boolean;
}

export async function mintPairingCode(
  origin: string | null,
  userId: string | null = null,
): Promise<PairingCode> {
  const params = new URLSearchParams();
  if (origin) params.set('origin', origin);
  if (userId) {
    params.set('user', userId);
    // See "User rename wire aliases" in docs/temporary-measures.md.
    params.set('operator', userId);
  }
  const query = params.toString();
  const url = `${GATEWAY_AUTH}/pairing-code${query ? `?${query}` : ''}`;
  const post = (headers?: Record<string, string>) => pageFetch(url, {
    method: 'POST',
    credentials: 'same-origin',
    headers,
  });
  const [approval, { sha256Bytes }] = await Promise.all([loadApprovalKey(), loadSha256()]);
  let unsigned = false;
  try {
    await approval.ensureAttestedApprovalKey();
  } catch (err) {
    if (!(err instanceof ApprovalAttestationCancelled) || isTauri()) throw err;
    unsigned = true;
  }
  const queryDigest = Array.from(sha256Bytes(new TextEncoder().encode(query)), byte => byte.toString(16).padStart(2, '0')).join('');
  const res = unsigned ? await post() : await approval.fetchWithOwnerApproval({
    cardKind: 'pairing-mint', threadId: '', cardOrRequestId: queryDigest, decision: 'mint',
  }, headers => {
    if (!headers[approval.HEADER_APPROVAL_SIGNATURE]) throw new Error('Approval key signing is unavailable');
    return post(headers);
  });
  if (!res.ok) throw new Error(await gatewayErrorReason(res));
  const body = await res.json() as Omit<PairingCode, 'unsigned'>;
  return { ...body, unsigned };
}

export type PairingRedemption =
  | { kind: 'paired' }
  | { kind: 'approval-setup'; key: SessionApprovalKey };

async function redeemOnce(
  code: string,
  label: string | undefined,
  key: SessionApprovalKey | undefined,
  canSetUp: boolean,
): Promise<PairingRedemption | AwaitingOwner> {
  const res = await pageFetch(`${GATEWAY_AUTH}/pair`, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      code, label,
      approval_key: key && { approval_key_id: key.id, public_key_spki: key.publicKeySpki },
    }),
  });
  if (isAwaitingOwner(res)) return AWAITING_OWNER;
  if (!res.ok) throw new Error(await gatewayErrorReason(res));
  const body = await res.json() as { approval_setup?: boolean; device_id?: string; renewal_token?: string };
  if (body.device_id && body.renewal_token && isTauri()) {
    await rememberDesktopPairing(body.device_id, body.renewal_token);
  }
  return body.approval_setup && key && canSetUp ? { kind: 'approval-setup', key } : { kind: 'paired' };
}

export async function redeemPairingCode(
  code: string,
  label?: string,
  onWaiting: () => void = () => {},
  signal?: AbortSignal,
): Promise<PairingRedemption> {
  const approval = isPairingSecret(code) ? await loadApprovalKey() : undefined;
  const key = approval && await approval.generateEphemeralKey();
  const canSetUp = approval?.canUseWebAuthn() ?? false;
  return untilOwnerAllows(() => redeemOnce(code, label, key, canSetUp), onWaiting, signal);
}

export async function pairDesktopWindow(onWaiting: () => void = () => {}): Promise<void> {
  if (!isTauri()) throw new Error('not running in the Lucidos desktop app');
  const minted = await invoke<{ code: string }>('mint_pairing_code');
  const code = minted?.code?.trim();
  if (!code) throw new Error('the desktop app minted no pairing code');
  await redeemPairingCode(code, DESKTOP_DEVICE_LABEL, onWaiting);
}
