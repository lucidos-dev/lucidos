import type { ComponentChildren } from 'preact';
import { settingsGateway } from '../../store/actions/settingsGateway';
import { ChangeServerRow } from './ChangeServerRow';
import { MobileAccessPage } from './MobileAccessPage';
import { RemoteGatewayPageNotice, SettingsGatewaySwitcher } from './remoteGatewaySections';
import { UpdatesPage } from './UpdatesPage';
import { UsersSection } from './UsersSection';

function ThisGatewayOnly({ page, children }: { page: string; children: ComponentChildren }) {
  const gateway = settingsGateway.value;
  return (
    <>
      <SettingsGatewaySwitcher />
      {gateway === null ? children : <RemoteGatewayPageNotice gateway={gateway} page={page} />}
    </>
  );
}

export function GatewayAccessPage() {
  return (
    <>
      <ChangeServerRow />
      <SettingsGatewaySwitcher />
      <MobileAccessPage gateway={settingsGateway.value} />
    </>
  );
}

export function GatewayUpdatesPage() {
  return <ThisGatewayOnly page="Updates & Installs"><UpdatesPage /></ThisGatewayOnly>;
}

export function GatewayUsersPage() {
  return (
    <>
      <SettingsGatewaySwitcher />
      <UsersSection gateway={settingsGateway.value} />
    </>
  );
}
