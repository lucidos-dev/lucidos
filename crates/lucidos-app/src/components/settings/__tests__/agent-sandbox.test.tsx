// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';

vi.mock('../../../api/client', async (original) => ({
  ...(await original<typeof import('../../../api/client')>()),
  setPreference: vi.fn(async () => {}),
}));
vi.mock('../../../store/store', async (original) => ({
  ...(await original<typeof import('../../../store/store')>()),
  showConfirm: vi.fn(async () => true),
}));

import { SettingsView } from '../SettingsView';
import { agentSandboxAppArmor, agentSandboxDockerReachable, agentSandboxMetadataUnguarded, preferences, settingsSubview, showConfirm } from '../../../store/store';
import { installGlobalClick } from '../../../store/globalClick';
import { setPreference } from '../../../api/client';

let host: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  host = document.createElement('div');
  document.body.appendChild(host);
  settingsSubview.value = 'permissions';
});
afterEach(() => {
  render(null, host);
  host.remove();
  settingsSubview.value = 'main';
  agentSandboxDockerReachable.value = false;
  preferences.value = { status: 'not-loaded' };
  agentSandboxAppArmor.value = null;
  agentSandboxMetadataUnguarded.value = false;
});

const executable = '/opt/lucidos/runtime/lucidos-1.0/lucidos-engine';

async function mount(unsandboxed?: string) {
  preferences.value = { status: 'loaded', data: unsandboxed === undefined ? {} : { agents_unsandboxed: unsandboxed } };
  await act(() => { render(<SettingsView />, host); });
  return host.querySelector<HTMLInputElement>('[data-search-anchor="agent-sandbox:unsandboxed"] input')!;
}

it.each([undefined, 'false'])('shows Sandbox agents ON for the safe default %s', async (value) => {
  const toggle = await mount(value);
  expect(toggle.checked).toBe(true);
  expect(toggle.getAttribute('aria-label')).toBe('Sandbox agents');
});

it('writes agents_unsandboxed=true when the owner turns Sandbox agents OFF', async () => {
  const toggle = await mount('false');
  await act(() => { toggle.click(); });
  expect(showConfirm).toHaveBeenCalledOnce();
  await vi.waitFor(() => expect(setPreference).toHaveBeenCalledWith('agents_unsandboxed', 'true', undefined));
});

it('keeps sandboxing when the owner cancels disabling it', async () => {
  vi.mocked(showConfirm).mockResolvedValueOnce(false);
  const toggle = await mount('false');
  await act(() => { toggle.click(); });
  expect(setPreference).not.toHaveBeenCalled();
  await vi.waitFor(() => expect(toggle.checked).toBe(true));
});

it('shows OFF for unsandboxed agents and writes false when switched ON', async () => {
  const toggle = await mount('true');
  expect(toggle.checked).toBe(false);
  await act(() => { toggle.click(); });
  expect(showConfirm).not.toHaveBeenCalled();
  expect(setPreference).toHaveBeenCalledWith('agents_unsandboxed', 'false', undefined);
});

it('replaces the general warning with the executable, manual steps and exact copyable profile', async () => {
  const filename = 'lucidos-engine-source-example';
  const text = `abi <abi/4.0>,\ninclude <tunables/global>\nprofile ${filename} "${executable}" flags=(unconfined) {\n  userns,\n}\n`;
  const writeText = vi.fn(async () => {});
  vi.stubGlobal('navigator', Object.create(navigator, { clipboard: { value: { writeText } } }));
  const uninstallClick = installGlobalClick();
  try {
    await mount();
    await act(() => {
      agentSandboxMetadataUnguarded.value = true;
      agentSandboxAppArmor.value = { executable, kind: 'missing-profile', profile: { filename, text } };
    });
    expect(host.textContent).toContain('AppArmor blocks part of the agent sandbox');
    expect(host.textContent).toContain(executable);
    expect(host.textContent).toContain(`sudo apparmor_parser -r /etc/apparmor.d/${filename}`);
    expect(host.textContent).toContain('Restart this workspace');
    expect(host.textContent).toContain('including agents');
    expect(host.textContent).not.toContain('On this system the sandbox cannot stop a trigger');
    expect(host.querySelector('pre code')?.textContent).toBe(text);
    host.querySelector<HTMLButtonElement>('[aria-label="Copy AppArmor profile"]')?.click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(text));
  } finally {
    uninstallClick();
    vi.unstubAllGlobals();
  }
});

it.each(['unshare', 'setgroups'])('names the existing profile and its refused %s step', async (step) => {
  agentSandboxAppArmor.value = { executable, kind: 'profile-denied', profile: 'existing-engine', step };
  await mount();
  expect(host.textContent).toContain('existing-engine');
  expect(host.textContent).toContain(step);
  expect(host.textContent?.includes('userns,')).toBe(step === 'unshare');
  expect(host.textContent?.includes('This affects every process under that profile')).toBe(step === 'unshare');
  expect(host.textContent).not.toContain('The gateway does not get this profile');
  expect(host.textContent).not.toContain('/etc/apparmor.d/');
  expect(host.querySelector('pre code')).toBeNull();
});

it('names both profiles when AppArmor switches to its default profile during the probe', async () => {
  agentSandboxAppArmor.value = {
    executable, kind: 'profile-denied', profile: 'unprivileged_userns', step: 'setgroups',
    starting_profile: 'local-engine',
  };
  await mount();
  expect(host.textContent).toContain('AppArmor profile unprivileged_userns refused setgroups');
  expect(host.textContent).toContain('The engine started under local-engine');
  expect(host.textContent).not.toContain('userns,');
  expect(host.querySelector('pre code')).toBeNull();
});

it('only shows AppArmor repair while the sandbox is enabled', async () => {
  agentSandboxMetadataUnguarded.value = true;
  agentSandboxAppArmor.value = { executable, kind: 'missing-profile', profile: { filename: 'example', text: 'profile' } };
  await mount('false');
  expect(host.textContent).toContain('AppArmor blocks part of the agent sandbox');
  await act(() => { preferences.value = { status: 'loaded', data: { agents_unsandboxed: 'true' } }; });
  expect(host.textContent).not.toContain('AppArmor');
  expect(host.textContent).not.toContain('Landlock still confines');
  expect(host.textContent).not.toContain('On this system the sandbox cannot stop a trigger');
});

it('shows the path without install instructions when AppArmor cannot represent it', async () => {
  agentSandboxAppArmor.value = { executable, kind: 'missing-profile', profile: null };
  await mount();
  expect(host.textContent).toContain(executable);
  expect(host.textContent).toContain('cannot generate an AppArmor profile');
  expect(host.querySelector('pre code')).toBeNull();
  expect(host.textContent).not.toContain('apparmor_parser');
});

it('keeps the generic metadata warning without suggesting an AppArmor change', async () => {
  agentSandboxMetadataUnguarded.value = true;
  await mount();
  expect(host.textContent).toContain('On this system the sandbox cannot stop a trigger');
  expect(host.textContent).not.toContain('Allowing unprivileged user namespaces');
  expect(host.textContent).not.toContain('AppArmor');
});

it.each([true, false])('says that agents can use Docker only where they can: %s', async (reachable) => {
  agentSandboxDockerReachable.value = reachable;
  await mount();
  const note = 'Agents in this workspace may use Docker. A container can start programs outside the sandbox.';
  expect(host.textContent?.includes(note)).toBe(reachable);
});
