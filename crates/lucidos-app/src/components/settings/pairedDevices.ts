
import { GatewayError, revokePairedDevice, revokePairedDeviceIfStale } from '../../api/client/control';
import { forgetOldDeviceRecords } from '../../api/client/settings';
import type { DeviceInfo } from '../../api/types';
import { loadDevices } from '../../store/actions/devices';
import { ensureAttestedApprovalKey } from '../../store/approvalKey';
import { ApprovalAttestationCancelled } from '../../store/approvalPrompt';
import { countWords } from '../../utils/formatTime';
import { errorDetail } from '../../utils/errorDetail';
import { showConfirm, showToast } from '../../store/store';
import { deviceRowName, newestDeviceObservation } from './deviceSections';
import { revokeConfirmMessage } from './gatewayDevicePairings';

export type RevokeTarget = { deviceId: string; gateway: string | null };

export function revokeTarget(row: DeviceInfo, servingGateway: string | null, servingManageRefused: boolean): RevokeTarget | undefined {
  const via = row.revoke_via;
  if (via?.route === 'caller-home') return { deviceId: via.device_id, gateway: null };
  if (via?.route === 'this-gateway' && !servingManageRefused) {
    return { deviceId: via.device_id, gateway: servingGateway };
  }
}

export async function revokeWorkspaceDevice(
  row: DeviceInfo, target: RevokeTarget, options: { current: boolean; lastPairedHere: boolean; servingGateway: string | null },
): Promise<void> {
  const label = deviceRowName(row);
  const relayed = row.access?.kind === 'relayed';
  const message = revokeConfirmMessage({ label, isSelf: options.current, isLast: relayed ? undefined : options.lastPairedHere });
  const extra = relayed
    ? `\n\nIts notifications from this workspace stop once ${options.servingGateway ?? 'this gateway'} hears about it.`
    : '';
  if (!await showConfirm(message + extra, 'Revoke', { title: 'Revoke this device', variant: 'danger' })) return;
  try {
    await revokePairedDevice(target.deviceId, target.gateway);
    if (options.current) {
      window.location.reload();
      return;
    }
    showToast(`${label} can no longer reach this workspace`, 'success');
    await loadDevices();
  } catch (error) {
    showToast(`Couldn't revoke ${label}: ${errorDetail(error)}`, 'error');
  }
}

export type StaleRevoke = { row: DeviceInfo; target: RevokeTarget };

export async function revokeStaleDevices(targets: readonly StaleRevoke[], servingGateway: string | null): Promise<void> {
  const count = targets.length;
  if (!count) return;
  const label = `Revoke all ${count}`;
  const names = targets.map(({ row }) => deviceRowName(row)).join(', ');
  const relayed = targets.some(({ row }) => row.access?.kind === 'relayed');
  const extra = relayed
    ? `\n\nNotifications from this workspace to devices paired on another gateway stop once ${servingGateway ?? 'this gateway'} hears about the revoke.`
    : '';
  if (!await showConfirm(`Revoke access for these devices?\n\n${names}${extra}`, label, { variant: 'danger' })) return;
  const failures: string[] = [];
  for (const { row, target } of targets) {
    const name = deviceRowName(row);
    try {
      await revokePairedDeviceIfStale(target.deviceId, target.gateway);
    } catch (error) {
      if (error instanceof GatewayError && error.status === 409 && error.reasonKind === 'device-active') {
        failures.push(`${name} is active again`);
      } else if (error instanceof GatewayError && (error.isAbsent || error.status === 405 || error.reasonKind === 'remote-gateway-too-old')) {
        failures.push(`${name}: ${target.gateway ?? 'this gateway'} needs an update`);
      } else {
        failures.push(`${name}: ${errorDetail(error)}`);
      }
    }
  }
  const revoked = count - failures.length;
  if (failures.length) showToast(`Revoked ${revoked} of ${count}. Could not revoke ${failures.join('; ')}`, 'error');
  else showToast(`Revoked ${countWords(revoked, 'device')}`, 'success');
  await loadDevices();
}

export async function forgetOldRecords(rows: readonly DeviceInfo[]): Promise<void> {
  if (rows.length === 0) return;
  const count = rows.length;
  const message = `Forget ${countWords(count, 'old record')}? Their push and preferences in this workspace go too.`;
  if (!await showConfirm(message, 'Forget all', { variant: 'danger' })) return;
  try {
    const { deleted } = await forgetOldDeviceRecords(rows.map((row) => row.id), newestDeviceObservation(rows));
    if (deleted.length < count) {
      showToast(`Forgot ${deleted.length} of ${count} old records. The rest are no longer old or have changed.`, 'warning');
    } else {
      showToast(`Forgot ${countWords(deleted.length, 'old record')}`, 'success');
    }
    await loadDevices();
  } catch (error) {
    showToast(`Couldn't forget old records: ${errorDetail(error)}`, 'error');
  }
}

export async function setupDeviceApproval(): Promise<void> {
  try {
    await ensureAttestedApprovalKey(true);
    await loadDevices();
  } catch (error) {
    if (!(error instanceof ApprovalAttestationCancelled)) {
      showToast(`Couldn't set up device approval: ${errorDetail(error)}`, 'error');
    }
  }
}
