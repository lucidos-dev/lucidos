// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { MicrophoneList } from '../MicrophonePicker';
import { microphones } from '../../../store/microphones';
import { installFakeIosShell, type FakeIosShell } from '../../../utils/__tests__/fakeIosShell';

vi.mock('../../../store/microphones', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../store/microphones')>()),
  refreshMicrophones: vi.fn(async () => {}),
  watchMicrophones: vi.fn(() => () => {}),
}));

const getUserMedia = vi.fn();
let shell: FakeIosShell | null = null;
let host: HTMLElement;

const open = () => act(() => render(<MicrophoneList run={(fn) => () => fn()} />, host));

beforeEach(() => {
  vi.stubGlobal('navigator', { ...navigator, mediaDevices: { getUserMedia } });
  microphones.value = {
    status: 'loaded',
    data: [{ deviceId: 'a', label: '', kind: 'audioinput', groupId: '', toJSON: () => ({}) }],
  };
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  render(null, host);
  host.remove();
  shell?.remove();
  shell = null;
  microphones.value = { status: 'not-loaded' };
  vi.unstubAllGlobals();
});

it('drops the row that opens the microphone, and keeps the choices', () => {
  shell = installFakeIosShell();
  open();
  expect(host.querySelectorAll('[role="menuitemradio"]').length).toBeGreaterThan(0);
  expect(host.querySelector('[role="menuitem"]')).toBeNull();
  expect(host.querySelector('[role="separator"]')).toBeNull();
  expect(getUserMedia).not.toHaveBeenCalled();
});

it('keeps the row outside the shell', () => {
  open();
  expect(host.querySelector('[role="menuitem"]')).not.toBeNull();
});
