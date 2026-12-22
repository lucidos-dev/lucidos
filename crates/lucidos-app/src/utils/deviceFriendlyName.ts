import type { DeviceInfo } from '../api/types';
import { userAgentDeviceLabel } from './deviceLabel';


export interface DeviceNameSources {
  id: string;
  name?: string | null;
  pairingLabel?: string | null;
  description?: string;
  userAgent?: string | null;
}

export function deviceFriendlyName({ id, name, pairingLabel, description, userAgent }: DeviceNameSources): string {
  const chosen = [name, pairingLabel].find((n) => n != null && n.trim() !== '');
  if (chosen) return chosen;
  const short = id.slice(0, 8);
  const fallback = description || userAgentDeviceLabel(userAgent);
  return fallback ? `${fallback} (${short})` : `device-${short}`;
}

export function deviceName(
  id: string,
  device?: Partial<Pick<DeviceInfo, 'name' | 'pairing_label' | 'user_agent' | 'description' | 'access'>>,
  paired?: { label: string },
): string {
  return deviceFriendlyName({
    id: device?.access?.kind === 'relayed' ? device.access.native_id : id,
    name: device?.name,
    pairingLabel: paired?.label || device?.pairing_label,
    description: device?.description,
    userAgent: device?.user_agent,
  });
}
