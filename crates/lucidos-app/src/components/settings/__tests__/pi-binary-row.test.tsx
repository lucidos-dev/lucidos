// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import { lucidos } from '@lucidos/sdk';
import { AgentBinaryPath } from '../AgentBinaryPath';
import { ManagedAgentBinaryRow } from '../ManagedAgentBinaryRow';
import { PiBinaryRow } from '../PiBinaryRow';
import { PI_STATUS_POLL_MS } from '../../../hooks/usePiInstallStatus';
import { handleGlobalEvent } from '../../../store/actions/thread-sync';
import { piInstallProgress } from '../../../store/piInstall';
import { configuredProviders, toasts } from '../../../store/store';
import type { PiInstallStatus } from '../../../api/client/settings';

const { json } = vi.hoisted(() => ({ json: vi.fn() }));
vi.mock('../../../api/client/_core', async (original) => ({
  ...(await original<typeof import('../../../api/client/_core')>()),
  json,
}));

let host: HTMLElement;
let status: PiInstallStatus;

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  status = {
    state: 'not-installed', pinned_version: '1.7.0', archive_size_bytes: 59_000_000,
    source_host: 'github.com', installed_version: null, last_error: null, unmanaged: false, path: null,
    update_pending: false,
  };
  json.mockReset().mockImplementation(async (url: string) => (
    url.includes('/preferences') ? { success: true } : status
  ));
  piInstallProgress.value = null;
  toasts.value = [];
});

afterEach(() => {
  render(null, host);
  configuredProviders.value = null;
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const buttonNamed = (name: string) => [...host.querySelectorAll('button')].find(b => b.textContent?.trim() === name);
const statusReads = () => json.mock.calls.filter(([url]) => url.endsWith('/pi/status')).length;

async function mountBrokenOverride() {
  Object.assign(status, {
    unmanaged: true,
    last_error: 'Pi (`pi`) binary "/gone/pi" was not found. Fix or clear coding_agent_pi_path.',
  });
  vi.spyOn(lucidos.preferences, 'get').mockResolvedValue({ coding_agent_pi_path: '/gone/pi' });
  await mount();
  await vi.waitFor(() => expect(buttonNamed('Clear')?.disabled).toBe(false));
}

async function mount() {
  await act(async () => render(<PiBinaryRow />, host));
}

it.each([
  ['not-installed', 'Not installed · v1.7.0 · 59 MB · github.com'],
  ['installing', 'Downloading'],
  ['installed', 'v1.7.0Managed by Lucidos'],
  ['provider-missing', 'Pi needs a configured provider'],
  ['unavailable-on-this-platform', 'Unavailable on this platform'],
] as const)('shows the %s state after loading status', async (state, copy) => {
  status.state = state;
  if (state === 'installed') status.installed_version = status.pinned_version;
  await mount();
  expect(host.textContent).toContain(copy);
  expect(host.querySelector('input')).toBeNull();
});

it('says when the managed pi updates on the next turn, and still offers Remove', async () => {
  Object.assign(status, { state: 'installed', installed_version: '1.6.0', update_pending: true });
  await mount();
  expect(host.textContent).toContain('v1.6.0Managed by LucidosUpdates to v1.7.0 on the next Pi turn');
  expect(host.querySelector('.action-btn-danger')?.textContent).toBe('Remove');
});

it('shows progress and reloads after a failed download', async () => {
  await mount();
  await act(async () => {
    handleGlobalEvent('PiInstallStarted', { version: '1.7.0', updating: false });
    handleGlobalEvent('PiDownloadProgressed', { downloaded_bytes: 21_000_000, total_bytes: 59_000_000 });
  });
  expect(host.textContent).toContain('Downloading');
  expect(host.textContent).toContain('36%');
  expect(host.querySelector('.progress-bar-fill')?.getAttribute('style')).toContain('36%');
  await act(async () => {
    status.last_error = 'The archive did not match the expected SHA-256.';
    handleGlobalEvent('PiInstallFailed', { error: status.last_error });
  });
  expect(host.textContent).toContain(status.last_error);
  expect(host.querySelector('button')?.textContent).toBe('Retry');
});

it.each(['install', 'remove'] as const)('posts the %s operation', async (operation) => {
  if (operation === 'remove') status.state = 'installed';
  await mount();
  await act(async () => host.querySelector('button')!.click());
  expect(json.mock.calls.some(([url, init]) => url.endsWith(`/pi/${operation}`) && init?.method === 'POST')).toBe(true);
});

it('refreshes the row when a different client installs or removes Pi', async () => {
  await mount();
  await act(async () => {
    status.state = 'installed';
    status.installed_version = '1.7.0';
    handleGlobalEvent('PiInstalled', { version: '1.7.0' });
  });
  expect(host.textContent).toContain('Managed by Lucidos');
  await act(async () => {
    status.state = 'not-installed';
    status.installed_version = null;
    handleGlobalEvent('PiRemoved', {});
  });
  expect(host.textContent).toContain('Not installed');
});

it('refreshes the row after provider setup', async () => {
  status.state = 'provider-missing';
  await mount();
  expect(host.textContent).toContain('Set up a provider');

  await act(async () => {
    status.state = 'not-installed';
    configuredProviders.value = ['github-copilot'];
  });
  expect(host.textContent).toContain('Not installed');
});

it('keeps reading the status while a different workspace installs the shared pi', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  status.state = 'installing';
  await mount();
  expect(host.textContent).toContain('Downloading');

  await act(async () => { await vi.advanceTimersByTimeAsync(PI_STATUS_POLL_MS); });
  expect(host.textContent).toContain('Downloading');

  Object.assign(status, { state: 'installed', installed_version: '1.7.0' });
  await act(async () => { await vi.advanceTimersByTimeAsync(PI_STATUS_POLL_MS); });
  expect(host.textContent).toContain('Managed by Lucidos');

  const reads = statusReads();
  await act(async () => { await vi.advanceTimersByTimeAsync(PI_STATUS_POLL_MS * 3); });
  expect(statusReads()).toBe(reads);
});

it('keeps reading the status after one read fails while a different workspace installs', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  status.state = 'installing';
  await mount();

  json.mockRejectedValueOnce(new Error('503'));
  await act(async () => { await vi.advanceTimersByTimeAsync(PI_STATUS_POLL_MS); });
  await vi.waitFor(() => expect(host.textContent).toContain('Failed to load Pi status'));

  Object.assign(status, { state: 'installed', installed_version: '1.7.0' });
  await act(async () => { await vi.advanceTimersByTimeAsync(PI_STATUS_POLL_MS); });
  await vi.waitFor(() => expect(host.textContent).toContain('Managed by Lucidos'));
});

it('draws no path field for a broken override until the stored path is read', async () => {
  Object.assign(status, { unmanaged: true, last_error: 'Pi (`pi`) binary "/gone/pi" was not found.' });
  let answer: (prefs: Record<string, string>) => void = () => {};
  vi.spyOn(lucidos.preferences, 'get').mockReturnValue(new Promise(resolve => { answer = resolve; }));
  await mount();
  await vi.waitFor(() => expect(host.querySelector('.pi-binary-disclosure')?.getAttribute('aria-expanded')).toBe('true'));
  expect(host.querySelector('input')).toBeNull();

  await act(async () => answer({ coding_agent_pi_path: '/gone/pi' }));
  await vi.waitFor(() => expect(host.querySelector('input')?.value).toBe('/gone/pi'));
});

it('leads a broken override to its path instead of a Retry that cannot clear the error', async () => {
  await mountBrokenOverride();
  expect(host.querySelector('[role="alert"]')?.textContent).toContain('coding_agent_pi_path');
  expect(host.querySelector('[role="status"]')?.textContent).toBe('Unmanaged binary');
  expect(buttonNamed('Retry')).toBeUndefined();
  expect(buttonNamed('Install')).toBeUndefined();
  expect(host.querySelector('.pi-binary-disclosure')?.getAttribute('aria-expanded')).toBe('true');
  expect(host.querySelector('input')?.value).toBe('/gone/pi');
  expect(buttonNamed('Clear')?.disabled).toBe(false);
});

it('says the managed pi is back when the Pi path is cleared', async () => {
  await mountBrokenOverride();
  await act(async () => buttonNamed('Clear')!.click());
  expect(json.mock.calls.some(([url, init]) => url.includes('key=coding_agent_pi_path') && init?.method === 'DELETE')).toBe(true);
  expect(toasts.value.map(t => t.message)).toEqual(['Pi path cleared. Lucidos manages pi again']);
});

it('keeps a path typed before the field has painted', async () => {
  render(<AgentBinaryPath pref="coding_agent_pi_path" label="Pi" stored="" placeholder="" onChanged={() => {}} />, host);
  const input = host.querySelector('input')!;
  input.value = '/opt/pi';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 150)); });
  expect(input.value).toBe('/opt/pi');
  expect(buttonNamed('Save')?.disabled).toBe(false);
});

it('empties the field when the saved path is cleared', async () => {
  const props = { pref: 'coding_agent_codex_path', label: 'Codex', placeholder: '', onChanged: () => {} };
  await act(async () => render(<AgentBinaryPath {...props} stored="" />, host));
  const input = host.querySelector('input')!;
  await act(async () => {
    input.value = '/opt/codex';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => render(<AgentBinaryPath {...props} stored="/opt/codex" />, host));
  await act(async () => buttonNamed('Clear')!.click());
  await act(async () => render(<AgentBinaryPath {...props} stored="" />, host));
  expect(input.value).toBe('');
});

it('follows a path saved elsewhere after its own save', async () => {
  const props = { pref: 'coding_agent_codex_path', label: 'Codex', placeholder: '', onChanged: () => {} };
  await act(async () => render(<AgentBinaryPath {...props} stored="" />, host));
  const input = host.querySelector('input')!;
  await act(async () => {
    input.value = '/opt/codex';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => render(<AgentBinaryPath {...props} stored="/opt/codex" />, host));
  await act(async () => render(<AgentBinaryPath {...props} stored="/opt/other" />, host));
  expect(input.value).toBe('/opt/other');
  expect(buttonNamed('Save')?.disabled).toBe(true);
});

it('keeps the auto-detect wording for a backend Lucidos finds on its own', async () => {
  await act(async () => render(
    <AgentBinaryPath pref="coding_agent_codex_path" label="Codex" stored="/opt/codex" placeholder="" onChanged={() => {}} />,
    host,
  ));
  await act(async () => buttonNamed('Clear')!.click());
  expect(toasts.value.map(t => t.message)).toEqual(['Codex path cleared \u2014 auto-detecting again']);
});

it('keeps a path the user typed when the stored path is read after the edit', async () => {
  const draw = (stored: string) => render(
    <AgentBinaryPath pref="coding_agent_pi_path" label="Pi" stored={stored} placeholder="" onChanged={() => {}} />,
    host,
  );
  await act(async () => draw(''));
  const input = host.querySelector('input')!;
  await act(async () => {
    input.value = '/my/pi';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => draw('/late/pi'));
  expect(host.querySelector('input')?.value).toBe('/my/pi');
  expect(buttonNamed('Save')?.disabled).toBe(false);
});

it('follows the stored path again once a saved edit matches it', async () => {
  const draw = (stored: string) => render(
    <AgentBinaryPath pref="coding_agent_pi_path" label="Pi" stored={stored} placeholder="" onChanged={() => {}} />,
    host,
  );
  await act(async () => draw(''));
  const input = host.querySelector('input')!;
  await act(async () => {
    input.value = ' /my/pi ';
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => buttonNamed('Save')!.click());
  await act(async () => draw('/my/pi'));
  await act(async () => draw(''));
  expect(host.querySelector('input')?.value).toBe('');
  expect(buttonNamed('Save')?.disabled).toBe(true);
});

it('places row actions in the top header beside title and details, above the disclosure', async () => {
  status.state = 'installed';
  status.installed_version = '1.7.0';
  await mount();
  const piHead = host.querySelector('.pi-binary-head');
  expect(piHead).not.toBeNull();
  expect(piHead?.querySelector('.title')?.textContent).toBe('Pi');
  expect(piHead?.querySelector('.list-row-details')?.textContent).toContain('Managed by Lucidos');
  expect(piHead?.querySelector('.pi-binary-actions button')?.textContent).toBe('Remove');
  expect(piHead?.querySelector('.pi-binary-disclosure')).toBeNull();
  expect(host.querySelector('.pi-binary-disclosure')).not.toBeNull();

  const claude = AGENT_CATALOG.find((a) => a.id === 'claude-code')!;
  await act(async () => render(
    <ManagedAgentBinaryRow
      agent={claude}
      status={{
        agent: 'claude-code',
        state: 'installed',
        source: 'managed',
        path: '/opt/claude',
        installed_version: '2.1.337',
        latest_version: '2.1.337',
        archive_size_bytes: null,
        source_host: 'storage.googleapis.com',
        update_pending: false,
        skipped: false,
        last_error: null,
        check_error: null,
      }}
    />,
    host,
  ));
  const managedHead = host.querySelector('.pi-binary-head');
  expect(managedHead).not.toBeNull();
  expect(managedHead?.querySelector('.title')?.textContent).toBe('Claude Code');
  expect(managedHead?.querySelector('.list-row-details')?.textContent).toContain('Managed by Lucidos');
  expect(managedHead?.querySelector('.pi-binary-actions button')?.textContent).toBe('Remove');
  expect(managedHead?.querySelector('.pi-binary-disclosure')).toBeNull();
  expect(host.querySelector('.pi-binary-disclosure')).not.toBeNull();
});
