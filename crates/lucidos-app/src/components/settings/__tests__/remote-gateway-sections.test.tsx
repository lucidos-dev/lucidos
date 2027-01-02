// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../utils/basePath', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/basePath')>()),
  REMOTE_GATEWAY: 'cloud',
  HOME_REMOTE_GATEWAY: 'cloud',
  WORKSPACE_ID: 'workspace@cloud',
  HOME_WORKSPACE_ID: 'workspace@cloud',
  HOME_SCOPE_PATH: '/workspace@cloud/',
}));

vi.mock('../../../store/store', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/store')>()),
  showConfirm: vi.fn(async () => true),
  showToast: vi.fn(),
}));

vi.mock('../../../store/approvalKey', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/approvalKey')>()),
  confirmApprovalOobCode: vi.fn(),
}));

import { confirmApprovalOobCode } from '../../../store/approvalKey';
import { ApprovalAttestationCancelled, ApprovalAttestationError } from '../../../store/approvalPrompt';
import { showToast } from '../../../store/store';

import { loadRemoteGatewayDevices, loadRemoteGatewayUsers, recordRemoteGatewayUsers, remoteGatewayDevices, remoteGatewayUsers } from '../../../store/actions/remoteGatewayManage';
import { gatewayUsers } from '../../../store/actions/gatewayUsers';
import { PendingApprovalSection, RemoteGatewayDevicesSection, ThisGatewayDevicesSection } from '../remoteGatewaySections';
import { repairGapState } from '../../../store/eventGap';
import { panelRefreshSucceeded, panelRefreshing, runPanelRefresh } from '../../../store/panelRefresh';
import { pairedRemoteGateways, selectSettingsGateway } from '../../../store/actions/settingsGateway';
import type { RemoteGateway } from '../../../api/client/control';
import { GatewayAccessPage, GatewayUsersPage } from '../GatewayGroupPages';

let host: HTMLDivElement;
const discovery = '/~/api/v1/remote-gateways';
const cloud = { name: 'cloud', address: 'https://cloud.example.com' } as RemoteGateway;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  gatewayUsers.value = { status: 'loaded', data: { users: [], relayed: [] } };
  pairedRemoteGateways.value = { status: 'loaded', data: [cloud] };
  vi.stubGlobal('fetch', vi.fn(async () => Response.json([cloud])));
  selectSettingsGateway('cloud');
});

afterEach(() => {
  act(() => { render(null, host); });
  vi.unstubAllGlobals();
  host.remove();
  remoteGatewayDevices.value = { status: 'not-loaded' };
  remoteGatewayUsers.value = { status: 'not-loaded' };
});

const titles = () => [...host.querySelectorAll('.settings-section-title')].map((t) => t.textContent);

describe('pending approval sessions on this gateway', () => {
  it.each([true, false])('keeps the pending code retryable after attestation (cancelled: %s)', async cancelled => {
    vi.mocked(showToast).mockClear();
    const error = cancelled ? new ApprovalAttestationCancelled() : new ApprovalAttestationError('Gateway unavailable');
    vi.mocked(confirmApprovalOobCode).mockRejectedValueOnce(error);
    vi.stubGlobal('EventSource', class {
      constructor() {
        queueMicrotask(() => this.onmessage?.(new MessageEvent('message', { data: JSON.stringify([
          { device_id: 'phone', device_label: 'Test phone', expires_in_mins: 3 },
        ]) })));
      }
      onmessage?: (event: MessageEvent) => void;
      close() {}
    });
    await act(async () => render(<PendingApprovalSection />, host));
    const field = await vi.waitFor(() => {
      const input = host.querySelector<HTMLInputElement>('[aria-label="8-digit approval confirmation code"]');
      expect(input).not.toBeNull();
      return input!;
    });
    await act(async () => {
      field.value = '1234-5678';
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const confirm = [...host.querySelectorAll('button')].find(button => button.textContent === 'Confirm')!;
    await act(async () => confirm.click());
    expect(confirmApprovalOobCode).toHaveBeenCalledWith('1234-5678');
    expect(field.value).toBe('1234-5678');
    expect(confirm.disabled).toBe(false);
    if (cancelled) expect(showToast).not.toHaveBeenCalled();
    else expect(showToast).toHaveBeenCalledWith(expect.stringContaining(error.message), 'error');
  });

  it('replaces the full list on reconnect and closes when the Devices tab unmounts', async () => {
    const streams: TestEventSource[] = [];
    class TestEventSource {
      onmessage: ((event: MessageEvent) => void) | null = null;
      onerror: (() => void) | null = null;
      close = vi.fn();
      constructor(readonly url: string) { streams.push(this); }
      snapshot(rows: unknown[]) {
        act(() => this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(rows) })));
      }
    }
    vi.stubGlobal('EventSource', TestEventSource);
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (url.endsWith('/auth/session')) return Response.json({ paired: true, device_id: 'dev-self' });
      return Response.json([]);
    }));
    await act(async () => { render(<ThisGatewayDevicesSection />, host); });
    await vi.waitFor(() => expect(streams).toHaveLength(1));
    expect(streams[0].url).toBe('/~/api/v1/auth/approval-keys/oob/pending/events');
    expect(titles()).toEqual(['On this gateway']);

    const laptop = { device_id: 'dev-laptop', device_label: 'Test laptop', expires_in_mins: 3 };
    streams[0].snapshot([laptop]);
    expect(titles()).toEqual(["Confirm another device's approval session", 'On this gateway']);
    expect(host.textContent).toContain('Test laptop is waiting · expires in 3 min');
    const codeField = () => host.querySelector<HTMLInputElement>('[aria-label="8-digit approval confirmation code"]')!;
    act(() => {
      codeField().value = '1234';
      codeField().dispatchEvent(new Event('input', { bubbles: true }));
    });

    act(() => streams[0].onerror?.());
    streams[0].snapshot([laptop]);
    expect(codeField().value).toBe('1234');

    act(() => streams[0].onerror?.());
    expect(titles()).toEqual(['On this gateway']);
    expect(host.querySelector('.error-text')?.textContent).toContain('pending approval sessions');
    streams[0].snapshot([{ device_id: 'dev-phone', device_label: 'Test phone', expires_in_mins: 1 }]);
    expect(host.textContent).not.toContain('Test laptop is waiting');
    expect(host.textContent).toContain('Test phone is waiting · expires in 1 min');

    act(() => repairGapState());
    expect(streams[0].close).toHaveBeenCalledOnce();
    expect(streams).toHaveLength(2);
    streams[1].snapshot([]);
    expect(titles()).toEqual(['On this gateway']);
    act(() => { render(null, host); });
    expect(streams[1].close).toHaveBeenCalledOnce();
  });

  it.each(['fresh', 'refused', 'silent'])('waits for a new snapshot when refresh is %s', async (result) => {
    type Stream = { onmessage?: (event: MessageEvent) => void; onerror?: () => void };
    const streams: Stream[] = [];
    vi.stubGlobal('EventSource', class implements Stream {
      onmessage?: (event: MessageEvent) => void;
      onerror?: () => void;
      close() {}
      constructor() { streams.push(this); }
    });
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (url.endsWith('/auth/session')) return Response.json({ paired: true, device_id: 'dev-self' });
      return Response.json([]);
    }));
    vi.useFakeTimers();
    try {
      await act(async () => { render(<ThisGatewayDevicesSection />, host); });
      await vi.waitFor(() => expect(streams).toHaveLength(1));
      const succeeded = panelRefreshSucceeded.value;
      void runPanelRefresh();
      expect(streams).toHaveLength(2);
      expect(streams[0].onmessage).toBeNull();
      await act(async () => {
        if (result === 'refused') streams[1].onerror?.();
        if (result === 'fresh') streams[1].onmessage?.(new MessageEvent('message', { data: '[]' }));
        await vi.advanceTimersByTimeAsync(result === 'silent' ? 30_000 : 0);
      });
      expect(panelRefreshing.value).toBe(false);
      expect(panelRefreshSucceeded.value).toBe(succeeded + (result === 'fresh' ? 1 : 0));
    } finally {
      act(() => { render(null, host); });
      vi.useRealTimers();
    }
  });
});

describe('remote gateway devices', () => {
  it("lists the remote gateway's devices under its name, each with Revoke", async () => {
    vi.mocked(fetch).mockResolvedValueOnce(Response.json([{ id: 'b1', label: 'Office laptop', paired_at: '2026-01-01T00:00:00Z' }]));
    await loadRemoteGatewayDevices('cloud');
    act(() => { render(<RemoteGatewayDevicesSection gateway="cloud" />, host); });
    expect(titles()).toEqual(['On cloud']);
    expect(host.textContent).toContain('Office laptop');
    expect(host.querySelector('input[type="checkbox"]')).toBeNull();
    await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="Actions for Office laptop"]')!.click());
    expect(document.querySelector('[role="menu"]')?.textContent).toContain('Revoke access');
  });

  it('says how to turn the grant on when the remote gateway refuses', async () => {
    vi.mocked(fetch).mockResolvedValueOnce(Response.json({ reason: 'manage-not-granted' }, { status: 403 }));
    await loadRemoteGatewayDevices('cloud');
    act(() => { render(<RemoteGatewayDevicesSection gateway="cloud" />, host); });
    expect(host.querySelector('[data-role="manage-not-granted"]')?.textContent).toContain('Paired gateways');
  });

  it('asks to update a remote gateway too old for the hop', async () => {
    vi.mocked(fetch).mockResolvedValueOnce(Response.json({ reason: 'remote-gateway-too-old' }, { status: 409 }));
    await loadRemoteGatewayDevices('cloud');
    act(() => { render(<RemoteGatewayDevicesSection gateway="cloud" />, host); });
    expect(host.querySelector('[data-role="remote-gateway-too-old"]')?.textContent).toContain('Update cloud');
  });
});

const pressed = () => [...host.querySelectorAll('[aria-pressed="true"]')].map((b) => b.textContent);

describe('the Gateway group in a remote workspace', () => {
  it("opens on the workspace's gateway and shows only its users", () => {
    recordRemoteGatewayUsers('cloud', { users: [{ id: 'u1', name: 'Sam', emails: [], device_ids: ['b1'] }], relayed: [] });
    act(() => { render(<GatewayUsersPage />, host); });
    expect(pressed()).toEqual(['cloud']);
    expect(titles()).toEqual(['On cloud']);
    expect(host.textContent).toContain('Sam');
  });

  it('shows this gateway once the switcher picks it', () => {
    act(() => { render(<GatewayUsersPage />, host); });
    const thisGateway = [...host.querySelectorAll('button')].find((b) => b.textContent === 'This gateway')!;
    act(() => { thisGateway.click(); });
    expect(pressed()).toEqual(['This gateway']);
    expect(titles()).toEqual(['On this gateway']);
  });

  it('falls back to this gateway when the picked one is no longer paired', () => {
    pairedRemoteGateways.value = { status: 'loaded', data: [] };
    act(() => { render(<GatewayUsersPage />, host); });
    expect(titles()).toEqual(['On this gateway']);
  });

  it('asks to update a remote gateway too old to manage', async () => {
    vi.mocked(fetch).mockResolvedValueOnce(Response.json({ reason: 'remote-gateway-too-old' }, { status: 409 }));
    await loadRemoteGatewayUsers('cloud');
    act(() => { render(<GatewayUsersPage />, host); });
    expect(host.querySelector('[data-role="remote-gateway-too-old"]')).not.toBeNull();
  });

  it('names the remote gateway when its users fail to load', async () => {
    vi.mocked(fetch).mockResolvedValueOnce(Response.json({ error: 'unreachable' }, { status: 502 }));
    await loadRemoteGatewayUsers('cloud');
    act(() => { render(<GatewayUsersPage />, host); });
    expect(host.querySelector('.error-text')?.textContent).toContain('users on cloud');
  });

  it('shows a failed gateway list and keeps the way back to this gateway', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({ error: 'unreachable' }, { status: 502 })));
    await act(async () => { render(<GatewayUsersPage />, host); });
    await vi.waitFor(() => expect(host.querySelector('.error-text')?.textContent).toContain('remote gateways'));
    expect([...host.querySelectorAll('button')].map((b) => b.textContent)).toContain('This gateway');
  });

  it('opens Access through the selected Admin hop and saves to that gateway', async () => {
    const external = {
      external_address: 'https://cloud.example.com', source: 'file', locked: false,
      env_var: 'LUCIDOS_EXTERNAL_ADDRESS', suggestions: [], probe: null, public_port: null,
    };
    const reads: Record<string, unknown> = {
      '/control/network-config': { gateway_bind: 'all', detected_tailscale_ip: null },
      '/control/tailnet-status': { magic_dns_name: null, serve_origin: null, reason: null },
      '/control/tls': { source: 'none', https_origin: null },
      '/control/external-address': external,
      '/auth/gateways': [],
    };
    const prefix = '/~/api/v1/remote-gateways/cloud/admin';
    const fetch = vi.fn(async (url: string, init?: RequestInit) => {
      if (url === discovery) return Response.json([cloud]);
      const path = url.slice(prefix.length);
      expect(url.startsWith(prefix)).toBe(true);
      expect(reads).toHaveProperty(path);
      return Response.json(init?.method === 'PUT' ? { ...external, ...JSON.parse(String(init.body)) } : reads[path]);
    });
    vi.stubGlobal('fetch', fetch);
    await act(async () => { render(<GatewayAccessPage />, host); });
    await vi.waitFor(() => expect(host.querySelector('input[aria-label="External address"]')).not.toBeNull());
    expect(fetch.mock.calls.map(([url]) => url).filter((url) => url !== discovery).sort())
      .toEqual(Object.keys(reads).map((path) => prefix + path).sort());
    expect(host.textContent).not.toMatch(/Pair a device|Pairing requests|This device|Remote gateways/);
    const address = host.querySelector<HTMLInputElement>('input[aria-label="External address"]')!;
    act(() => {
      address.value = 'https://new.example.com';
      address.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { [...host.querySelectorAll('button')].find((b) => b.textContent === 'Save')!.click(); });
    expect(fetch).toHaveBeenLastCalledWith(`${prefix}/control/external-address`, expect.objectContaining({
      method: 'PUT', body: JSON.stringify({ external_address: 'https://new.example.com' }),
    }));
  });

  it('shows remote permissions read-only and mints and unpairs through the same Admin hop', async () => {
    const prefix = `${discovery}/cloud/admin`;
    const pairing = {
      id: 'paired-1', label: 'Office', paired_at: '2026-01-01T00:00:00Z',
      may_manage: true, may_control: false, may_admin: false, remote_starts: 'deny',
    };
    const reads: Record<string, unknown> = {
      '/control/network-config': { gateway_bind: 'all' },
      '/control/tailnet-status': {},
      '/control/tls': { source: 'none' },
      '/control/external-address': {
        external_address: cloud.address, source: 'file', locked: false, suggestions: [],
      },
    };
    let pairings = [pairing];
    const fetch = vi.fn(async (url: string, init?: RequestInit) => {
      if (url === discovery) return Response.json([cloud]);
      expect(url.startsWith(prefix)).toBe(true);
      const path = url.slice(prefix.length);
      if (path === '/auth/gateways') return Response.json(pairings);
      if (path === '/auth/gateway-pairing-code' && init?.method === 'POST') {
        return Response.json({ code: 'remote-secret-example', expires_in_secs: 600 });
      }
      if (path === '/auth/gateways/paired-1' && init?.method === 'DELETE') {
        pairings = [];
        return new Response(null, { status: 204 });
      }
      expect(reads).toHaveProperty(path);
      return Response.json(reads[path]);
    });
    vi.stubGlobal('fetch', fetch);
    const click = (label: string) => act(async () => {
      [...host.querySelectorAll('button')].find((b) => b.textContent === label)!.click();
    });
    await act(async () => { render(<GatewayAccessPage />, host); });
    await vi.waitFor(() => expect(host.textContent).toContain('Permissions for Office'));
    expect(host.textContent).toContain('Only a device paired directly with cloud can change pairing permissions.');
    const permissions = host.querySelector('.gateway-pairing-card')!;
    expect([...permissions.querySelectorAll('input')].map((input) => [input.checked, input.disabled]))
      .toEqual([[true, true], [false, true], [false, true]]);
    expect(permissions.querySelector<HTMLButtonElement>('button[aria-label="Thread starts"]')?.disabled).toBe(true);
    await click('+ Add gateway');
    const draft = host.querySelectorAll('.gateway-pairing-card')[1];
    expect(draft.querySelector('input, button[aria-label="Thread starts"]')).toBeNull();
    await click('Create secret');
    expect(fetch).toHaveBeenCalledWith(`${prefix}/auth/gateway-pairing-code`, expect.objectContaining({ method: 'POST' }));
    await vi.waitFor(() => expect(draft.textContent).toContain('remote-secret-example'));
    expect(draft.textContent).toContain(cloud.address);
    await click('Unpair');
    expect(fetch).toHaveBeenCalledWith(`${prefix}/auth/gateways/paired-1`, expect.objectContaining({ method: 'DELETE' }));
    await vi.waitFor(() => expect(host.textContent).not.toContain('Permissions for Office'));
  });

  it.each([
    ['admin-not-granted', 403, 'Paired gateways'],
    ['remote-gateway-too-old', 409, 'Update cloud'],
  ])('explains remote Access refusal %s without falling back to local calls', async (reasonKind, status, copy) => {
    const fetch = vi.fn(async (url: string) => {
      if (url === discovery) return Response.json([cloud]);
      expect(url.startsWith(`${discovery}/cloud/admin/`)).toBe(true);
      return Response.json({ error: 'refused', reason_kind: reasonKind }, { status });
    });
    vi.stubGlobal('fetch', fetch);
    await act(async () => { render(<GatewayAccessPage />, host); });
    await vi.waitFor(() => expect(host.querySelector(`[data-role="${reasonKind}"]`)?.textContent).toContain(copy));
    expect(fetch).toHaveBeenCalled();
    expect(host.querySelector('input[aria-label="External address"]')).toBeNull();
  });
});
