// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { MicrophoneList } from '../MicrophonePicker';
import { microphones, nameMicrophones } from '../../../store/microphones';
import { preferences } from '../../../store/store';

vi.mock('../../../store/microphones', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/microphones')>()),
  nameMicrophones: vi.fn(async () => {}),
  refreshMicrophones: vi.fn(async () => {}),
  watchMicrophones: vi.fn(() => () => {}),
}));

let host: HTMLDivElement;
const closeMenu = vi.fn();
const run = (action: () => void) => (_event: MouseEvent) => {
  closeMenu();
  action();
};

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  vi.clearAllMocks();
});

afterEach(() => {
  render(null, host);
  host.remove();
  preferences.value = { status: 'not-loaded' };
  microphones.value = { status: 'not-loaded' };
});

function microphone(deviceId: string, label: string): MediaDeviceInfo {
  return { deviceId, label, kind: 'audioinput', groupId: '', toJSON: () => ({}) };
}

it('moves the checkmark when a preference update arrives with the menu already open', () => {
  microphones.value = { status: 'loaded', data: [microphone('a', 'Desk'), microphone('b', 'Headset')] };
  preferences.value = { status: 'loaded', data: { voice_input_device: 'a' } };
  act(() => render(<MicrophoneList run={run} />, host));
  expect(host.querySelector('[aria-checked="true"]')?.textContent).toBe('✓Desk');

  act(() => { preferences.value = { status: 'loaded', data: { voice_input_device: 'b' } }; });
  expect(host.querySelector('[aria-checked="true"]')?.textContent).toBe('✓Headset');
});

it('requests microphone names without running the menu-closing action wrapper', () => {
  microphones.value = { status: 'loaded', data: [microphone('a', '')] };
  act(() => render(<MicrophoneList run={run} />, host));
  const request = host.querySelector<HTMLButtonElement>('[role="menuitem"]');
  expect(request).not.toBeNull();
  act(() => request?.click());
  expect(nameMicrophones).toHaveBeenCalledOnce();
  expect(closeMenu).not.toHaveBeenCalled();
});
