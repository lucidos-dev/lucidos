// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { DeviceInfo } from '../../../api/types';
import { devices } from '../../../store/actions/devices';
import { processSSEForReferences } from '../../../store/actions/entityReferences';
import { pairedRemoteGateways, selectSettingsGateway } from '../../../store/actions/settingsGateway';
import { ensureAttestedApprovalKey } from '../../../store/approvalKey';
import { ApprovalAttestationCancelled } from '../../../store/approvalPrompt';
import { preferences, settingsSubview, showConfirm, showToast } from '../../../store/store';
import { SettingsView } from '../SettingsView';

vi.mock('../../../utils/basePath', async (original) => ({
  ...(await original<typeof import('../../../utils/basePath')>()),
  REMOTE_GATEWAY: 'serving',
  WORKSPACE_ID: 'example@serving',
}));
vi.mock('../../../store/store', async (original) => ({
  ...(await original<typeof import('../../../store/store')>()),
  showConfirm: vi.fn(async () => true),
  showToast: vi.fn(),
}));
vi.mock('../../../store/approvalKey', async (original) => ({
  ...(await original<typeof import('../../../store/approvalKey')>()),
  ensureAttestedApprovalKey: vi.fn(),
}));

const at = '2026-12-20T09:00:00.000221Z';
const paired = { kind: 'paired-here', paired_at: at, last_seen_at: at, stale: false } as const;
const relayed = {
  ...paired, kind: 'relayed', pairing_id: 'relay', pairing_label: 'Home gateway', native_id: 'native',
} as const;
const pills = [
  { name: 'serving', gateway_id: 'serving-identity' },
  { name: 'office', gateway_id: 'office-identity' },
] as import('../../../api/client/control').RemoteGateway[];

function row(id: string, name: string | null, extra: Partial<DeviceInfo> = {}): DeviceInfo {
  return {
    id, name, pairing_label: null, user_agent: null, push_enabled: false,
    created_at: at, last_seen_at: at, ...extra,
  };
}

let host: HTMLDivElement;
let rows: DeviceInfo[];
const request = vi.fn<(url: string, init?: RequestInit) => Promise<Response>>();

beforeEach(() => {
  vi.clearAllMocks();
  host = document.createElement('div');
  document.body.append(host);
  rows = [];
  request.mockReset().mockImplementation(async (url) => {
    if (url.endsWith('/auth/session')) return Response.json({ paired: false });
    if (url.endsWith('/remote-gateways')) return Response.json(pills);
    if (url.endsWith('/office/manage/devices')) return Response.json({ error: 'Not granted', reason: 'manage-not-granted' }, { status: 403 });
    if (url.endsWith('/manage/users')) return Response.json({ users: [], relayed: [] });
    if (url === '/api/v1/devices') return Response.json({ devices: rows });
    return Response.json([]);
  });
  vi.stubGlobal('fetch', request);
  preferences.value = { status: 'loaded', data: {} };
  pairedRemoteGateways.value = { status: 'loaded', data: pills };
  selectSettingsGateway('serving');
  settingsSubview.value = 'devices';
});

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  settingsSubview.value = 'main';
  vi.unstubAllGlobals();
});

async function mount() {
  devices.value = { status: 'loaded', data: rows };
  await act(async () => render(<SettingsView />, host));
}

function button(label: string): HTMLButtonElement {
  const item = [...document.querySelectorAll('button')].find((el) =>
    el.getAttribute('aria-label') === label || el.textContent === label);
  expect(item, label).toBeDefined();
  return item!;
}

it('uses the joined rows in the serving pill, with no second gateway list', async () => {
  rows = [
    row('phone', 'New iPhone', { access: paired, standing: 'active', opened_in_workspace: false }),
    row('relay:desktop', 'Desktop', {
      access: relayed, standing: 'current', approval: 'desktop-key', description: 'Lucidos desktop app on macOS',
      revoke_via: { route: 'caller-home', device_id: 'desktop' },
    }),
    row('legacy', 'Older browser'),
  ];
  await mount();
  const list = host.querySelector('[data-search-anchor="devices:list"]')!;
  expect(list.querySelector('.list-row')?.textContent).toContain('DesktopThis device');
  expect(list.textContent).toContain('Lucidos desktop app on macOS');
  expect(list.textContent).toContain('Paired with this gateway');
  expect(list.textContent).toContain('Approves with the desktop key');
  expect(list.textContent).not.toContain('No saved approval key');
  expect(list.textContent).not.toContain('Not paired');
  expect(list.textContent).toContain('Older browser');
  expect(list.textContent).toContain('Not opened in this workspace yet');
  expect((list.querySelector('[aria-label="Push for New iPhone"]') as HTMLInputElement).disabled).toBe(true);
  expect(request.mock.calls.map(([url]) => url)).not.toContain('/~/api/v1/remote-gateways/serving/manage/devices');
});

it('distinguishes unnamed devices with identical descriptions', async () => {
  rows = [
    row('phone123456', null, { description: 'Safari on iOS', access: paired }),
    row('phone987654', null, { description: 'Safari on iOS', access: paired }),
    row('older-browser', null, { user_agent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) Safari/604.1' }),
  ];
  await mount();
  expect(host.textContent).toContain('Safari on iOS (phone123)');
  expect(host.textContent).toContain('Safari on iOS (phone987)');
  expect(host.textContent).toMatch(/Safari[^()]*\(older-br\)/);
});

it('takes a remote row only to a pill with the same durable gateway id', async () => {
  rows = [
    row('relay:phone', 'Office phone', {
      access: { ...relayed, pairing_label: 'Another label' }, standing: 'active',
      revoke_via: { route: 'remote', device_id: 'native', home_gateway_id: 'office-identity' },
    }),
    row('relay:tablet', 'Unmatched tablet', {
      access: { ...relayed, pairing_label: 'office' }, standing: 'active',
      revoke_via: { route: 'remote', device_id: 'tablet', home_gateway_id: 'not-our-office' },
    }),
  ];
  await mount();
  await act(async () => button('Actions for Unmatched tablet').click());
  expect(button('Paired with office. Revoke it there.').disabled).toBe(true);
  expect(document.querySelector('[role="menu"]')?.textContent).not.toContain('Manage on office');
  await act(async () => button('Actions for Unmatched tablet').click());
  await act(async () => button('Actions for Office phone').click());
  await act(async () => button('Manage on office').click());
  await vi.waitFor(() => expect(host.querySelector('[data-role="manage-not-granted"]')?.textContent).toContain('office'));
  expect(request.mock.calls.some(([, init]) => init?.method === 'DELETE')).toBe(false);
});

it('passes the revoke target verbatim to the serving gateway and refreshes the list', async () => {
  const target = 'native:opaque';
  rows = [row('not-the-target', 'Spare phone', {
    access: paired, standing: 'active', revoke_via: { route: 'this-gateway', device_id: target },
  })];
  await mount();
  const defaults = request.getMockImplementation()!;
  request.mockImplementation(async (url, init) => {
    if (init?.method === 'DELETE') {
      rows = [];
      return new Response(null, { status: 204 });
    }
    return defaults(url, init);
  });
  await act(async () => button('Actions for Spare phone').click());
  await act(async () => button('Revoke access').click());
  expect(request).toHaveBeenCalledWith('/~/api/v1/remote-gateways/serving/manage/devices/native%3Aopaque', { method: 'DELETE' });
  await vi.waitFor(() => {
    expect(showToast).toHaveBeenCalledWith('Spare phone can no longer reach this workspace', 'success');
    expect(host.textContent).not.toContain('Spare phone');
  });
});

it.each([404, 405])('bulk-revokes only actionable stale pairings, failing closed on %s', async (unsupported) => {
  rows = [
    row('relay:active', 'Just returned', { access: { ...relayed, stale: true }, standing: 'stale', revoke_via: { route: 'caller-home', device_id: 'returning' } }),
    row('relay:success', 'Spare phone', { access: { ...relayed, stale: true }, standing: 'stale', revoke_via: { route: 'caller-home', device_id: 'spare' } }),
    row('older', 'Spare laptop', { access: { ...paired, stale: true }, standing: 'stale', revoke_via: { route: 'this-gateway', device_id: 'laptop' } }),
    row('unroutable', 'Other tablet', { access: { ...relayed, stale: true }, standing: 'stale' }),
  ];
  await mount();
  request.mockImplementation(async (url) => {
    if (url.includes('/returning/')) return Response.json({ reason: 'device-active' }, { status: 409 });
    if (url.includes('/spare/')) return new Response(null, { status: 204 });
    if (url.includes('/laptop/')) return new Response(null, { status: unsupported });
    return Response.json({ devices: rows });
  });
  await act(async () => button('Revoke all 3').click());
  expect(showConfirm).toHaveBeenCalledWith(expect.stringContaining('Just returned'), 'Revoke all 3', expect.anything());
  expect(request).toHaveBeenCalledWith('/~/api/v1/auth/devices/returning/revoke-if-stale', { method: 'POST' });
  await vi.waitFor(() => expect(showToast).toHaveBeenCalledWith(expect.stringMatching(/Revoked 1 of 3.*Just returned is active again.*serving needs an update/s), 'error'));
  expect(request).toHaveBeenCalledWith('/~/api/v1/remote-gateways/serving/manage/devices/laptop/revoke-if-stale', { method: 'POST' });
  expect(request.mock.calls.some(([, init]) => init?.method === 'DELETE')).toBe(false);
});

it('forgets only the displayed old records and preserves the observation precision', async () => {
  const newest = '2026-12-20T09:00:00.000229Z';
  rows = [
    row('old:one', 'Old phone', { standing: 'old' }),
    row('old:two', 'Recently revoked', { standing: 'old', last_seen_at: newest }),
    row('unknown', 'Unknown device'),
  ];
  await mount();
  request.mockImplementation(async (url) => url.includes('/old-records')
    ? Response.json({ deleted: ['old:one'] })
    : Response.json({ devices: rows.slice(1) }));
  await act(async () => button('Forget all').click());
  const [url, init] = request.mock.calls.find(([, opts]) => opts?.method === 'DELETE')!;
  expect(new URL(url, 'https://example.test').searchParams.get('observed_at')).toBe(newest);
  expect(JSON.parse(init!.body as string)).toEqual({ ids: ['old:one', 'old:two'] });
  await vi.waitFor(() => expect(showToast).toHaveBeenCalledWith(expect.stringMatching(/Forgot 1 of 2/), 'warning'));
});

it('refreshes approval after Set up and an access event, with no toast on cancellation', async () => {
  rows = [row('self', 'This phone', { standing: 'current', approval: 'none', access: relayed })];
  vi.mocked(ensureAttestedApprovalKey).mockRejectedValueOnce(new ApprovalAttestationCancelled());
  await mount();
  await act(async () => button('Set up').click());
  await vi.waitFor(() => {
    expect(ensureAttestedApprovalKey).toHaveBeenCalledOnce();
    expect(button('Set up').disabled).toBe(false);
  });
  expect(showToast).not.toHaveBeenCalled();
  vi.mocked(ensureAttestedApprovalKey).mockImplementationOnce(async () => {
    rows = [{ ...rows[0], approval: 'passkey' }];
    return {} as Awaited<ReturnType<typeof ensureAttestedApprovalKey>>;
  });
  await act(async () => button('Set up').click());
  expect(ensureAttestedApprovalKey).toHaveBeenCalledTimes(2);
  expect(ensureAttestedApprovalKey).toHaveBeenNthCalledWith(2, true);
  await vi.waitFor(() => expect(host.textContent).toContain('Approves with a passkey'));
  rows = [];
  await act(async () => processSSEForReferences('DeviceAccessChanged', {}));
  await vi.waitFor(() => expect(host.textContent).toContain('No devices registered'));
  expect(host.textContent).not.toContain('This phone');
});

it('renames an unopened pairing and ignores trailing blur after Escape or Enter', async () => {
  rows = [row('not:registered', 'Spare phone', { access: paired, standing: 'active', opened_in_workspace: false })];
  await mount();
  request.mockImplementation(async (url) => {
    if (url.endsWith('/name')) return Response.json({ success: true });
    return Response.json({ devices: rows });
  });
  async function fillName() {
    await act(async () => button('Actions for Spare phone').click());
    await act(async () => button('Rename').click());
    const field = host.querySelector<HTMLInputElement>('[aria-label="Rename Spare phone"]')!;
    act(() => {
      field.value = 'New name';
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    return field;
  }
  const canceled = await fillName();
  act(() => {
    canceled.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    canceled.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
  });
  expect(request.mock.calls.filter(([, init]) => init?.method === 'PUT')).toHaveLength(0);
  const confirmed = await fillName();
  act(() => {
    confirmed.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    confirmed.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
  });
  await vi.waitFor(() => expect(request).toHaveBeenCalledWith('/~/api/v1/remote-gateways/serving/manage/devices/not%3Aregistered/name', expect.objectContaining({
    method: 'PUT', body: '{"name":"New name"}',
  })));
  expect(request.mock.calls.filter(([, init]) => init?.method === 'PUT')).toHaveLength(1);
});

it('does not offer rename for a serving pairing when its management grant is refused', async () => {
  rows = [row('unopened', 'Unopened phone', { access: paired, standing: 'active', opened_in_workspace: false })];
  const defaults = request.getMockImplementation()!;
  request.mockImplementation(async (url, init) => url.endsWith('/serving/manage/users')
    ? Response.json({ error: 'Not granted', reason: 'manage-not-granted' }, { status: 403 })
    : defaults(url, init));
  await mount();
  await vi.waitFor(() => expect(host.querySelector('[data-role="manage-not-granted"]')).not.toBeNull());
  await act(async () => button('Actions for Unopened phone').click());
  expect(document.querySelector('[role="menu"]')?.textContent).not.toContain('Rename');
});

it('reports a failed live re-read of a previously loaded directory', async () => {
  rows = [row('cached', 'Cached phone', { standing: 'active', access: paired })];
  await mount();
  expect(host.textContent).toContain('Cached phone');
  request.mockResolvedValueOnce(Response.json({ error: 'Directory unavailable' }, { status: 500 }));
  await act(async () => processSSEForReferences('DeviceAccessChanged', {}));
  await vi.waitFor(() => expect(host.querySelector('.error-text')?.textContent).toContain('Directory unavailable'));
  expect(host.textContent).not.toContain('No devices registered');
});

it('keeps a failed read visible rather than drawing an empty device list', async () => {
  devices.value = { status: 'failed', error: 'Engine unavailable' };
  await act(async () => render(<SettingsView />, host));
  expect(host.querySelector('.error-text')?.textContent).toContain('devices');
  expect(host.textContent).not.toContain('No devices registered');
});
