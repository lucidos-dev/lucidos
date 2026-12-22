// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../utils/basePath', async (original) => ({
  ...(await original<typeof import('../../../utils/basePath')>()),
  REMOTE_GATEWAY: null,
  WORKSPACE_ID: 'example',
}));

import { SettingsView } from '../SettingsView';
import { preferences, settingsSubview } from '../../../store/store';
import { devices } from '../../../store/actions/devices';
import { pairedRemoteGateways, selectSettingsGateway } from '../../../store/actions/settingsGateway';

const host = document.createElement('div');

afterEach(() => {
  act(() => { render(null, host); });
  host.remove();
  settingsSubview.value = 'main';
  vi.unstubAllGlobals();
});

it('offers a live confirmation above the device list in a direct workspace', async () => {
  const streams: TestEventSource[] = [];
  class TestEventSource {
    onmessage?: (event: MessageEvent) => void;
    close() {}
    constructor() { streams.push(this); }
  }
  vi.stubGlobal('EventSource', TestEventSource);
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    if (url.endsWith('/auth/session')) return Response.json({ paired: true, device_id: 'dev-self' });
    return Response.json([]);
  }));
  preferences.value = { status: 'loaded', data: {} };
  devices.value = { status: 'loaded', data: [] };
  pairedRemoteGateways.value = { status: 'loaded', data: [] };
  selectSettingsGateway(null);
  settingsSubview.value = 'devices';
  document.body.append(host);
  await act(async () => { render(<SettingsView />, host); });
  expect(host.querySelector('[aria-label="8-digit approval confirmation code"]')).toBeNull();
  await vi.waitFor(() => expect(streams).toHaveLength(1));
  act(() => streams[0].onmessage?.(new MessageEvent('message', {
    data: JSON.stringify([{ device_id: 'dev-other', device_label: 'Test tablet', expires_in_mins: 5 }]),
  })));
  const confirmation = host.querySelector('[aria-label="8-digit approval confirmation code"]')!;
  const devicesList = host.querySelector('[data-search-anchor="devices:list"]')!;
  expect(confirmation.compareDocumentPosition(devicesList)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
});
