import { beforeEach, describe, expect, it, vi } from 'vitest';
import { GatewayError, type GatewayUsersResponse, type PairedDevice } from '../../api/client/control';
import gatewayHop from '../../../../lucidos-gateway/src/gateway_hop.rs?raw';
import { handlerBody, stripComments } from '../__tests__/sourceScan';

const listPairedDevices = vi.fn<(gateway: string | null) => Promise<PairedDevice[]>>();
const listGatewayUsers = vi.fn<(gateway: string | null) => Promise<GatewayUsersResponse>>();

vi.mock('../../api/client/control', async (original) => ({
  ...(await original<typeof import('../../api/client/control')>()),
  listPairedDevices: (gateway: string | null) => listPairedDevices(gateway),
  listGatewayUsers: (gateway: string | null) => listGatewayUsers(gateway),
}));

async function pick(gateway: string): Promise<void> {
  (await import('./settingsGateway')).selectSettingsGateway(gateway);
}

describe('remote gateway lists', () => {
  beforeEach(async () => {
    vi.resetModules();
    listPairedDevices.mockReset();
    listGatewayUsers.mockReset();
    await pick('cloud');
  });

  it('reads the named gateway, never this one', async () => {
    listPairedDevices.mockResolvedValue([]);
    const { loadRemoteGatewayDevices, remoteGatewayDevices } = await import('./remoteGatewayManage');
    await loadRemoteGatewayDevices('cloud');
    expect(listPairedDevices).toHaveBeenCalledWith('cloud');
    expect(remoteGatewayDevices.value).toEqual({ status: 'loaded', data: [] });
  });

  it('a missing grant is a settled answer, not a failure', async () => {
    const hop = handlerBody(gatewayHop, 'pub static MANAGE: Hop = Hop');
    const kind = /not_granted_kind:\s*"([^"]+)"/.exec(hop)?.[1];
    expect(kind).toBeDefined();
    listGatewayUsers.mockRejectedValue(new GatewayError('not granted', 403, kind));
    const { loadRemoteGatewayUsers, remoteGatewayUsers } = await import('./remoteGatewayManage');
    await loadRemoteGatewayUsers('cloud');
    expect(remoteGatewayUsers.value).toEqual({ status: 'loaded', data: { refused: 'not-granted' } });
  });

  it('a remote gateway too old for the hop is a settled answer', async () => {
    const kind = /pub const REASON_TOO_OLD:[^=]+?=\s*"([^"]+)"/.exec(stripComments(gatewayHop))?.[1];
    expect(kind).toBeDefined();
    listPairedDevices.mockRejectedValue(new GatewayError('too old', 409, kind));
    const { loadRemoteGatewayDevices, remoteGatewayDevices } = await import('./remoteGatewayManage');
    await loadRemoteGatewayDevices('cloud');
    expect(remoteGatewayDevices.value).toEqual({ status: 'loaded', data: { refused: 'too-old' } });
  });

  it('an unreachable remote gateway fails, so it never reads as an empty list', async () => {
    listPairedDevices.mockRejectedValue(new GatewayError('could not be reached', 502, 'transport'));
    const { loadRemoteGatewayDevices, remoteGatewayDevices } = await import('./remoteGatewayManage');
    await loadRemoteGatewayDevices('cloud');
    expect(remoteGatewayDevices.value.status).toBe('failed');
  });

  it('an unknown remote gateway fails rather than reading as no gateway', async () => {
    const e = new GatewayError("no remote gateway called 'cloud'", 404, 'no-remote-gateway');
    expect(e.isAbsent).toBe(false);
    listGatewayUsers.mockRejectedValue(e);
    const { loadRemoteGatewayUsers, remoteGatewayUsers } = await import('./remoteGatewayManage');
    await loadRemoteGatewayUsers('cloud');
    expect(remoteGatewayUsers.value.status).toBe('failed');
  });

  it('a switch to another gateway blanks the list and drops the late answer', async () => {
    let answerCloud: (devices: PairedDevice[]) => void = () => {};
    listPairedDevices.mockImplementation((gateway) => (gateway === 'cloud'
      ? new Promise((resolve) => { answerCloud = resolve; })
      : Promise.resolve([])));
    const { loadRemoteGatewayDevices, remoteGatewayDevices } = await import('./remoteGatewayManage');
    const cloud = loadRemoteGatewayDevices('cloud');
    await pick('office');
    await loadRemoteGatewayDevices('office');
    expect(remoteGatewayDevices.value).toEqual({ status: 'loaded', data: [] });
    answerCloud([{ id: 'late' } as PairedDevice]);
    await cloud;
    expect(remoteGatewayDevices.value).toEqual({ status: 'loaded', data: [] });
  });

  it('does not expose the previous gateway’s devices while the next pill is mounting', async () => {
    listPairedDevices.mockResolvedValue([{ id: 'opaque', label: 'Cloud phone', paired_at: '2026-01-01T00:00:00Z' }]);
    const { loadRemoteGatewayDevices, remoteGatewayDevicesFor } = await import('./remoteGatewayManage');
    await loadRemoteGatewayDevices('cloud');
    expect(remoteGatewayDevicesFor('cloud').status).toBe('loaded');
    await pick('office');
    expect(remoteGatewayDevicesFor('office').status).toBe('not-loaded');
  });

  it('a reload for a gateway no longer picked leaves the shown list alone', async () => {
    listPairedDevices.mockResolvedValue([]);
    const { loadRemoteGatewayDevices, remoteGatewayDevices } = await import('./remoteGatewayManage');
    await loadRemoteGatewayDevices('cloud');
    await pick('office');
    listPairedDevices.mockClear();
    await loadRemoteGatewayDevices('cloud');
    expect(listPairedDevices).not.toHaveBeenCalled();
    expect(remoteGatewayDevices.value).toEqual({ status: 'loaded', data: [] });
  });
});
