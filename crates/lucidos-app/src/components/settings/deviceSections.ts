import type { RemoteGateway } from '../../api/client/control';
import type { DeviceInfo } from '../../api/types';
import { formatAgoPhrase } from '../../utils/formatTime';
import { deviceName } from '../../utils/deviceFriendlyName';

export function timeAgo(iso: string, now: number): string {
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return '';
  const days = Math.floor((now - then) / 86_400_000);
  if (days <= 0) return 'today';
  if (days === 1) return 'yesterday';
  if (days < 30) return `${days} days ago`;
  const months = Math.floor(days / 30);
  return months === 1 ? 'a month ago' : `${months} months ago`;
}

export function groupDeviceSections(rows: DeviceInfo[], caller: string) {
  const current: DeviceInfo[] = [];
  const active: DeviceInfo[] = [];
  const stale: DeviceInfo[] = [];
  const old: DeviceInfo[] = [];
  const unknown: DeviceInfo[] = [];
  for (const row of rows) {
    if (row.standing === 'current' || (row.standing === undefined && row.id === caller)) current.push(row);
    else if (row.standing === 'stale') stale.push(row);
    else if (row.standing === 'old') old.push(row);
    else if (row.access) active.push(row);
    else unknown.push(row);
  }
  return { current, active, stale, old, unknown };
}

export function newestDeviceObservation(rows: readonly DeviceInfo[]): string {
  const utcSortKey = (iso: string) => iso.replace(/Z$/, '');
  return rows.reduce((newest, row) => utcSortKey(row.last_seen_at) > utcSortKey(newest) ? row.last_seen_at : newest, '');
}

export function deviceRowName(row: DeviceInfo): string {
  return deviceName(row.id, row);
}

export function submittedDeviceName(stored: string | null, displayed: string, typed: string): string | null | undefined {
  const trimmed = typed.trim();
  const next = trimmed === displayed ? stored : (trimmed || null);
  return next === stored ? undefined : next;
}

export function pairedGatewayLabel(row: DeviceInfo, servingGateway: string | null): string | undefined {
  if (row.access?.kind === 'paired-here') return servingGateway ?? 'this gateway';
  if (row.access?.kind === 'relayed') {
    return row.revoke_via?.route === 'caller-home' ? 'this gateway' : row.access.pairing_label;
  }
}

export function manageGatewayFor(row: DeviceInfo, pills: readonly RemoteGateway[]): string | undefined {
  const route = row.revoke_via;
  if (route?.route === 'remote') return pills.find((pill) => pill.gateway_id === route.home_gateway_id)?.name;
}

export function deviceFacts(row: DeviceInfo, isCurrent: boolean, servingGateway: string | null, now: number): string[] {
  const facts: string[] = [];
  const titled = row.name?.trim() || row.pairing_label?.trim();
  if (titled && row.description && row.description !== deviceRowName(row)) facts.push(row.description);
  const gateway = pairedGatewayLabel(row, servingGateway);
  if (gateway) {
    const paired = !isCurrent && row.access?.paired_at ? timeAgo(row.access.paired_at, now) : '';
    facts.push(`Paired with ${gateway}${paired ? ` ${paired}` : ''}`);
  }
  const seenAt = row.access?.last_seen_at ?? row.last_seen_at;
  const lastSeen = Date.parse(seenAt);
  if (row.opened_in_workspace === false) facts.push('Not opened in this workspace yet');
  else if (isCurrent) facts.push('Active now');
  else if (Number.isFinite(lastSeen)) {
    const day = timeAgo(seenAt, now);
    const when = day === 'today' && now - lastSeen < 3_600_000
      ? formatAgoPhrase(new Date(lastSeen), new Date(now))
      : day;
    facts.push(`Seen ${when}`);
  }
  return facts;
}
