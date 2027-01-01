import type { ComponentChildren } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import type { DeviceInfo } from '../../api/types';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { devices, getDeviceId, loadDevices, updateDeviceName } from '../../store/actions/devices';
import { loadGatewayUsers } from '../../store/actions/gatewayUsers';
import { setDevicePushEnabled } from '../../store/actions/push';
import { isManageRefusal, loadRemoteGatewayUsers, remoteGatewayUsersFor } from '../../store/actions/remoteGatewayManage';
import { pairedRemoteGateways, selectSettingsGateway, settingsGateway } from '../../store/actions/settingsGateway';
import { REMOTE_GATEWAY, WORKSPACE_ID } from '../../utils/basePath';
import { ArrivalList } from '../shared/ArrivalList';
import { Disclosure } from '../shared/Disclosure';
import { Explainer } from '../shared/Explainer';
import { LoadableError } from '../shared/LoadableError';
import { LoadingFade } from '../shared/LoadingFade';
import { SectionHeader } from '../shared/SectionHeader';
import { ListSkeletonOf } from '../shared/Skeleton';
import { useArrivals } from '../shared/arrivals';
import { DeviceRow, DeviceRevokeItem } from './DeviceRow';
import { DeviceUserPicker } from './UsersSection';
import { deviceFacts, deviceRowName, groupDeviceSections, manageGatewayFor, pairedGatewayLabel } from './deviceSections';
import { forgetOldRecords, revokeStaleDevices, revokeTarget, revokeWorkspaceDevice, setupDeviceApproval } from './pairedDevices';
import { usePairedDeviceSession } from './gatewayDevicePairings';
import { ManageRefused, PendingApprovalSection, RemoteGatewayDevicesSection, SettingsGatewaySwitcher, ThisGatewayDevicesSection, useRemoteGatewayLists } from './remoteGatewaySections';

const deviceIdOf = (row: DeviceInfo) => row.id;

export function DevicesPage() {
  const gateway = settingsGateway.value;
  const serving = gateway === REMOTE_GATEWAY;
  useRemoteGatewayLists(!serving);
  return <>
    <SettingsGatewaySwitcher />
    {serving ? <WorkspaceDevicesSection /> : gateway === null ? <ThisGatewayDevicesSection /> : <RemoteGatewayDevicesSection gateway={gateway} />}
  </>;
}

function WorkspaceDevicesSection() {
  const approvalDevice = usePairedDeviceSession(WORKSPACE_ID !== null);
  const list = devices.value;
  const loading = useDelayedLoading(list);
  const userList = REMOTE_GATEWAY === null ? null : remoteGatewayUsersFor(REMOTE_GATEWAY);
  const refusal = userList?.status === 'loaded' && isManageRefusal(userList.data) ? userList.data : null;
  useEffect(() => {
    if (REMOTE_GATEWAY !== null) void loadRemoteGatewayUsers(REMOTE_GATEWAY);
    else if (WORKSPACE_ID !== null) void loadGatewayUsers();
  }, []);
  return <>
    {approvalDevice !== null && <PendingApprovalSection key={approvalDevice} />}
    <div class="list-rows devices-workspace" data-search-anchor="devices:list">
      {refusal && REMOTE_GATEWAY !== null && <ManageRefused gateway={REMOTE_GATEWAY} refusal={refusal} />}
      {userList?.status === 'failed' && REMOTE_GATEWAY !== null && (
        <LoadableError noun={`device management on ${REMOTE_GATEWAY}`} error={userList.error} />
      )}
      {list.status === 'failed' && <LoadableError noun="devices" error={list.error} onRetry={() => void loadDevices()} />}
      <LoadingFade showSkeleton={loading} skeleton={<ListSkeletonOf containerClass="list-rows" row={() => <DeviceRow showPushSkeleton />} />}>
        {list.status === 'loaded' && <WorkspaceDeviceRows rows={list.data} manageRefused={refusal !== null} />}
      </LoadingFade>
    </div>
  </>;
}

function WorkspaceDeviceRows({ rows, manageRefused }: { rows: DeviceInfo[]; manageRefused: boolean }) {
  const pills = pairedRemoteGateways.value;
  const { current, active, stale, old, unknown } = groupDeviceSections(rows, getDeviceId());
  const arrived = useArrivals([...active, ...unknown].map(deviceIdOf));
  const [busy, setBusy] = useState(false);
  const [setupBusy, setSetupBusy] = useState(false);
  const lastPairedHere = rows.filter((row) => row.access?.kind === 'paired-here').length === 1;
  const staleTargets = stale.flatMap((row) => {
    const target = revokeTarget(row, REMOTE_GATEWAY, manageRefused);
    return target ? [{ row, target }] : [];
  });

  async function runBulk(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    try { await action(); } finally { setBusy(false); }
  }

  async function setUp() {
    if (setupBusy) return;
    setSetupBusy(true);
    try { await setupDeviceApproval(); } finally { setSetupBusy(false); }
  }

  function drawRow(row: DeviceInfo, isCurrent = false, markerClass?: string) {
    const target = revokeTarget(row, REMOTE_GATEWAY, manageRefused);
    const manage = manageGatewayFor(row, pills.status === 'loaded' ? pills.data : []);
    const pairingLabel = pairedGatewayLabel(row, REMOTE_GATEWAY);
    const name = deviceRowName(row);
    const oldRecord = row.standing === 'old';
    const pairedHere = row.access?.kind === 'paired-here';
    const canRename = pairedHere ? !manageRefused : WORKSPACE_ID !== null && row.opened_in_workspace !== false;
    const renameGateway = pairedHere ? REMOTE_GATEWAY ?? undefined : undefined;
    return <DeviceRow
      key={row.id}
      markerClass={markerClass}
      name={name}
      current={isCurrent}
      facts={deviceFacts(row, isCurrent, REMOTE_GATEWAY, Date.now())}
      approval={row.approval}
      onSetup={isCurrent && row.approval === 'none' ? () => void setUp() : undefined}
      setupBusy={setupBusy}
      push={oldRecord ? undefined : {
        enabled: row.push_enabled,
        disabled: row.opened_in_workspace === false || (!isCurrent && !row.push_enabled),
        onChange: (enabled) => void setDevicePushEnabled(row.id, enabled),
      }}
      rename={!oldRecord && canRename
        ? { stored: row.name, save: (next) => void updateDeviceName(row.id, next, name, renameGateway) }
        : undefined}
      picker={target && <DeviceUserPicker deviceId={target.deviceId} gateway={target.gateway} />}
      menu={target ? ({ run }) => <DeviceRevokeItem onClick={run(() => void revokeWorkspaceDevice(row, target, {
        current: isCurrent, lastPairedHere, servingGateway: REMOTE_GATEWAY,
      }))} /> : manage ? ({ run }) => (
        <button type="button" class="thread-overflow-item" role="menuitem" onClick={run(() => selectSettingsGateway(manage))}>
          Manage on {manage}
        </button>
      ) : pairingLabel ? () => (
        <button type="button" class="thread-overflow-item" role="menuitem" disabled>Paired with {pairingLabel}. Revoke it there.</button>
      ) : undefined}
    />;
  }

  if (!rows.length) return <div class="empty-state">No devices registered</div>;
  return <>
    {current.map((row) => drawRow(row, true))}
    {active.length > 0 && <>
      <div class="settings-section-title devices-access-heading">
        Devices with access
        <Explainer title="Devices with access">
          <p>Pairing controls access to the gateway. Push is set separately for this workspace.</p>
        </Explainer>
      </div>
      <ArrivalList items={active} keyOf={deviceIdOf} arrived={arrived}>
        {(row, markerClass) => drawRow(row, false, markerClass)}
      </ArrivalList>
    </>}
    {unknown.length > 0 && <>
      <div class="settings-section-title devices-access-heading">Other devices</div>
      <ArrivalList items={unknown} keyOf={deviceIdOf} arrived={arrived}>
        {(row, markerClass) => drawRow(row, false, markerClass)}
      </ArrivalList>
    </>}
    {stale.length > 0 && <DevicesFold title="Not seen for 30 days" count={stale.length} action={staleTargets.length > 0 && (
      <button type="button" class="action-btn action-btn-secondary" disabled={busy} onClick={() => void runBulk(() => revokeStaleDevices(staleTargets, REMOTE_GATEWAY))}>
        Revoke all {staleTargets.length}
      </button>
    )}>{stale.map((row) => drawRow(row))}</DevicesFold>}
    {old.length > 0 && <DevicesFold title="Old records" count={old.length} action={(
      <button type="button" class="action-btn action-btn-secondary" disabled={busy} onClick={() => void runBulk(() => forgetOldRecords(old))}>
        Forget all
      </button>
    )}>{old.map((row) => drawRow(row))}</DevicesFold>}
  </>;
}

function DevicesFold({ title, count, action, children }: {
  title: string;
  count: number;
  action: ComponentChildren;
  children: ComponentChildren;
}) {
  const [open, setOpen] = useState(false);
  return <>
    <SectionHeader title={title} count={count} collapsed={!open} onToggle={() => setOpen(!open)} actions={action} />
    <Disclosure open={open}>{children}</Disclosure>
  </>;
}
