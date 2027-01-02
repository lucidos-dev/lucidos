// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
vi.mock('../../utils/basePath', async () => ({
  ...await vi.importActual('../../utils/basePath'), WORKSPACE_ID: 'dev@cloud', REMOTE_GATEWAY: 'cloud',
}));
import { connectionStatus, engineRestartNewVersion, engineRestarting } from '../../store/store';
import { remoteConnectionFailure } from '../../utils/remoteConnection';
import { viewportIsMobile } from '../../utils/viewport';
import { ConnectionBanner } from './ConnectionBanner';

let container: HTMLDivElement | null = null;

function mount(): HTMLDivElement {
  container = document.createElement('div');
  act(() => render(<ConnectionBanner layout="desktop" />, container!));
  return container;
}

afterEach(() => {
  if (container) {
    act(() => render(null, container!));
    container = null;
  }
  remoteConnectionFailure.value = null;
  connectionStatus.value = 'connecting';
  engineRestarting.value = false;
  engineRestartNewVersion.value = false;
  viewportIsMobile.value = false;
});

it('offers the picker instead of a local Start for an unreachable remote when disconnected', () => {
  connectionStatus.value = 'disconnected';
  remoteConnectionFailure.value = { reason: 'Remote timed out', reason_kind: 'timeout' };
  const el = mount();
  expect(el.textContent).toContain('Cannot reach @cloud');
  expect(el.querySelector('a')?.getAttribute('href')).toBe('/~/?pick');
  expect(el.querySelector('button')).toBeNull();
});

it('keeps the restarting and switching-version banner instead of flashing Cannot reach @cloud during a restart', () => {
  connectionStatus.value = 'disconnected';
  engineRestarting.value = true;
  engineRestartNewVersion.value = false;
  remoteConnectionFailure.value = { reason: "The remote gateway 'cloud' could not be reached", reason_kind: 'transport' };
  const el = mount();
  expect(el.textContent).not.toContain('Cannot reach @cloud');
  expect(el.textContent).toContain('is restarting');
  expect(el.querySelector('.mini-spinner')).not.toBeNull();

  act(() => { engineRestartNewVersion.value = true; });
  expect(el.textContent).not.toContain('Cannot reach @cloud');
  expect(el.textContent).toContain('starting a new version');

  act(() => { engineRestarting.value = false; });
  expect(el.textContent).toContain('Cannot reach @cloud');
});

it('stays quiet while connected during debounced transient remote failures', () => {
  connectionStatus.value = 'connected';
  remoteConnectionFailure.value = { reason: "The remote gateway 'cloud' could not be reached", reason_kind: 'transport' };
  const el = mount();
  expect(el.textContent).toBe('');
});

it('keeps the starting banner instead of Cannot reach @cloud while starting', () => {
  connectionStatus.value = 'starting';
  remoteConnectionFailure.value = { reason: 'Remote timed out', reason_kind: 'timeout' };
  const el = mount();
  expect(el.textContent).not.toContain('Cannot reach @cloud');
  expect(el.textContent).toContain('is starting');
});

it('stays quiet during the initial connecting window', () => {
  connectionStatus.value = 'connecting';
  remoteConnectionFailure.value = { reason: 'Remote timed out', reason_kind: 'timeout' };
  const el = mount();
  expect(el.textContent).toBe('');
});
