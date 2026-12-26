// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { devices } from '../../../store/actions/devices';
import { selectSettingsGateway } from '../../../store/actions/settingsGateway';
import { DevicesPage } from '../DevicesPage';

const host = document.createElement('div');

afterEach(() => {
  act(() => render(null, host));
  host.remove();
  vi.unstubAllGlobals();
});

it('draws gateway-less rows without fetching a gateway list or inventing pairing status', async () => {
  const fetch = vi.fn(async () => new Response('<!doctype html>'));
  vi.stubGlobal('fetch', fetch);
  devices.value = { status: 'loaded', data: [{
    id: 'engine-device', name: 'Direct browser', pairing_label: null, user_agent: null,
    created_at: '2026-12-21T12:00:00Z', last_seen_at: '2026-12-21T12:00:00Z',
    push_enabled: false, standing: 'unknown', description: 'Firefox on Linux',
  }] };
  selectSettingsGateway(null);
  document.body.append(host);
  await act(async () => render(<DevicesPage />, host));
  expect(host.textContent).toContain('Direct browser');
  expect(host.textContent).toContain('Firefox on Linux');
  expect(host.textContent).not.toMatch(/Paired|Not paired|Old records|Can't approve/);
  expect(host.querySelector('.error-text')).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});
