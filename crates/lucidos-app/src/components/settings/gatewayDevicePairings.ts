import { useEffect, useState } from 'preact/hooks';
import { revokePairedDevice, type PairedDevice } from '../../api/client/control';
import { pairingSession } from '../../api/client/pairingSession';
import { loadPairedDevices, pairedDevices } from '../../store/actions/pairedDevices';
import { showConfirm, showToast } from '../../store/store';
import { errorDetail } from '../../utils/errorDetail';
import { timeAgo } from './deviceSections';

export function revokeConfirmMessage(device: { label: string; isSelf: boolean; isLast?: boolean }): string {
  const fromTheMachine =
    'Getting back in starts on the machine itself: open the Lucidos desktop app, '
    + 'which pairs itself, or run lucidos pair there.';
  if (device.isSelf && device.isLast) {
    return (
      'This is the device you are using, and the only one paired. Revoking it '
      + 'signs you out with nothing left that can reach this machine.\n\n'
      + fromTheMachine
    );
  }
  if (device.isSelf) {
    return (
      'This is the device you are using. Revoking it signs you out here, and '
      + 'getting back in takes a new pairing code.'
      + (device.isLast === false ? '\n\nYour other paired devices keep working.' : '')
    );
  }
  if (device.isLast) {
    return (
      `${device.label} is the only paired device. Revoking it leaves this `
      + 'machine with nothing paired.\n\n'
      + fromTheMachine
    );
  }
  return `Lucidos will stop answering ${device.label}. You can pair it again whenever you like.`;
}

export function deviceDetails(device: { paired_at: string; last_seen_at?: string }, now: number): string[] {
  const paired = timeAgo(device.paired_at, now);
  const seen = device.last_seen_at ? timeAgo(device.last_seen_at, now) : '';
  return [paired && `Paired ${paired}`, seen && `Last seen ${seen}`].filter(Boolean);
}

export function usePairedDeviceSession(enabled: boolean): string | null {
  const [selfId, setSelfId] = useState<string | null>(null);
  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    pairingSession(controller.signal)
      .then((s) => setSelfId(s.device_id ?? null))
      .catch(() => { if (!controller.signal.aborted) setSelfId(null); });
    return () => controller.abort();
  }, [enabled]);
  return enabled ? selfId : null;
}

export function usePairedDevices() {
  const selfId = usePairedDeviceSession(true);
  useEffect(() => { void loadPairedDevices(); }, []);
  return { paired: pairedDevices.value, selfId, reload: loadPairedDevices };
}

export async function revokePaired(
  device: PairedDevice,
  state: { name: string; selfId: string | null; count: number; reload: () => void },
): Promise<void> {
  const isSelf = state.selfId !== null && device.id === state.selfId;
  const confirmed = await showConfirm(
    revokeConfirmMessage({ label: state.name, isSelf, isLast: state.count === 1 }),
    'Revoke',
    { title: 'Revoke this device', variant: 'danger' },
  );
  if (!confirmed) return;
  try {
    await revokePairedDevice(device.id);
    if (isSelf) {
      window.location.reload();
      return;
    }
    showToast(`${state.name} can no longer reach this machine`, 'success');
    state.reload();
  } catch (e) {
    showToast(`Couldn't revoke ${state.name}: ${errorDetail(e)}`, 'error');
  }
}
