// @vitest-environment jsdom
import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CodingAgentUpdateStatus } from '../../../api/client/settings';

const {
  getCodingAgentUpdatesMock,
  installCodingAgentUpdatesMock,
  skipCodingAgentUpdatesMock,
  openSettingsSubviewMock,
  openProviderSettingsMock,
  openProviderBlockMock,
} = vi.hoisted(() => ({
  getCodingAgentUpdatesMock: vi.fn().mockResolvedValue([]),
  installCodingAgentUpdatesMock: vi.fn().mockResolvedValue(undefined),
  skipCodingAgentUpdatesMock: vi.fn().mockResolvedValue(undefined),
  openSettingsSubviewMock: vi.fn(),
  openProviderSettingsMock: vi.fn(),
  openProviderBlockMock: vi.fn(),
}));

vi.mock('../../../api/client/settings', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../api/client/settings')>();
  return {
    ...actual,
    getCodingAgentUpdates: getCodingAgentUpdatesMock,
    installCodingAgent: vi.fn().mockResolvedValue(undefined),
    installCodingAgentUpdates: installCodingAgentUpdatesMock,
    skipCodingAgentUpdates: skipCodingAgentUpdatesMock,
    removeCodingAgent: vi.fn().mockResolvedValue(undefined),
  };
});

vi.mock('../../../store/actions/menu', () => ({
  openSettingsSubview: openSettingsSubviewMock,
  openProviderSettings: openProviderSettingsMock,
  openProviderBlock: openProviderBlockMock,
}));

import {
  clearRecentlyInstalled,
  codingAgentUpdates,
  codingAgentUpdatesAnchor,
  codingAgentUpdatesRevision,
  handleCodingAgentInstallEvent,
  updateAgentProgress,
} from '../../../store/codingAgentUpdates';
import { ManagedAgentBinaryRow } from '../../settings/ManagedAgentBinaryRow';
import { CodingAgentUpdatesButton } from '../CodingAgentUpdatesButton';
import { CodingAgentUpdatesPopover, CodingAgentUpdatesSlot } from '../CodingAgentUpdatesPopover';
import { configuredProviders, connectionStatus } from '../../../store/store';

function makeStatus(overrides: Partial<CodingAgentUpdateStatus>): CodingAgentUpdateStatus {
  return {
    agent: 'claude-code',
    state: 'installed',
    source: 'managed',
    path: '/opt/claude',
    installed_version: '2.1.332',
    latest_version: '2.1.336',
    archive_size_bytes: 410_000_000,
    source_host: 'storage.googleapis.com',
    update_pending: true,
    skipped: false,
    provider_missing: false,
    last_error: null,
    check_error: null,
    ...overrides,
  };
}

let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  codingAgentUpdates.value = { status: 'not-loaded' };
  codingAgentUpdatesAnchor.value = null;
  updateAgentProgress('claude-code', null);
  updateAgentProgress('codex', null);
  clearRecentlyInstalled();
  getCodingAgentUpdatesMock.mockReset().mockResolvedValue([]);
  installCodingAgentUpdatesMock.mockClear();
  skipCodingAgentUpdatesMock.mockClear();
  openSettingsSubviewMock.mockClear();
});

afterEach(() => {
  render(null, host);
  host.remove();
  clearRecentlyInstalled();
  updateAgentProgress('claude-code', null);
  updateAgentProgress('codex', null);
  codingAgentUpdatesAnchor.value = null;
});

describe('managed coding agent progress UI', () => {
  it.each([
    { id: 'pi', label: 'Set up a provider', hint: 'Pi needs a configured provider', open: openProviderSettingsMock },
    { id: 'copilot', label: 'Sign in to GitHub Copilot', hint: 'Copilot needs GitHub Copilot sign-in', open: openProviderBlockMock },
  ] as const)('keeps install available while $id needs a provider', ({ id, label, hint, open }) => {
    const agent = AGENT_CATALOG.find((entry) => entry.id === id)!;
    render(<ManagedAgentBinaryRow agent={agent} status={makeStatus({
      agent: id, state: 'not-installed', source: 'not-found', installed_version: null,
      update_pending: false, provider_missing: true,
    })} />, host);
    expect(host.textContent).toContain('Not installed');
    expect(host.textContent).toContain(hint);
    const buttons = [...host.querySelectorAll('button')];
    expect(buttons.some((button) => button.textContent === 'Install')).toBe(true);
    buttons.find((button) => button.textContent === label)!.click();
    expect(open).toHaveBeenCalledOnce();
  });

  it('hides the numeric badge on the header button while updates are running', () => {
    const cc = makeStatus({ agent: 'claude-code' });
    codingAgentUpdates.value = { status: 'loaded', data: [cc] };
    render(<CodingAgentUpdatesButton />, host);
    const badge = host.querySelector<HTMLElement>('.coding-agent-updates-badge');
    expect(badge?.textContent).toBe('1');
    expect(badge?.classList.contains('badge')).toBe(true);
    expect(badge?.hasAttribute('data-badge-single')).toBe(true);
    expect(badge?.querySelector('.badge-ink')?.textContent).toBe('1');
    expect(host.querySelector('.mini-spinner')).toBeNull();

    act(() => {
      handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });
    });
    expect(host.querySelector('.mini-spinner')).not.toBeNull();
    expect(host.querySelector('.coding-agent-updates-badge')).toBeNull();
  });

  it('shows progress bar + percent in the popover and green version when one agent finishes', () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      const cc = makeStatus({ agent: 'claude-code', state: 'installing' });
      const codex = makeStatus({
        agent: 'codex',
        state: 'installing',
        installed_version: '0.172.0',
        latest_version: '0.174.0',
        archive_size_bytes: 165_000_000,
      });
      codingAgentUpdates.value = { status: 'loaded', data: [cc, codex] };
      codingAgentUpdatesAnchor.value = anchor;
      handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });
      handleCodingAgentInstallEvent('CodingAgentDownloadProgressed', {
        agent: 'claude-code',
        downloaded_bytes: 172_000_000,
        total_bytes: 410_000_000,
      });
      handleCodingAgentInstallEvent('CodingAgentInstalled', { agent: 'codex', version: '0.174.0' });
      codingAgentUpdates.value = {
        status: 'loaded',
        data: [
          cc,
          makeStatus({
            agent: 'codex',
            state: 'installed',
            installed_version: '0.174.0',
            latest_version: '0.174.0',
            update_pending: false,
          }),
        ],
      };

      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      expect(host.querySelector('.surface-title')?.textContent).toBe('Updating');
      expect(host.querySelectorAll('.surface-head button')).toHaveLength(0);
      expect(host.textContent).toContain('42%');
      expect(host.querySelector('.coding-agent-update-progress .progress-bar-fill')?.getAttribute('style')).toContain('42%');
      expect(host.querySelector('.coding-agent-update-done')?.textContent).toBe('v0.174.0');
      expect(host.querySelector('.coding-agent-update-done .coding-agent-update-done-icon')).not.toBeNull();
      expect(host.querySelector('.coding-agent-update-progress-done')).not.toBeNull();
    } finally {
      anchor.remove();
    }
  });

  it('starts at 0% instead of indeterminate before the first chunk arrives and shows Updated when done', () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      const cc = makeStatus({ agent: 'claude-code', state: 'installing' });
      codingAgentUpdates.value = { status: 'loaded', data: [cc] };
      codingAgentUpdatesAnchor.value = anchor;
      handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });

      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      expect(host.querySelector('.progress-bar-indeterminate')).toBeNull();
      expect(host.querySelector('.coding-agent-update-progress .progress-bar-fill')?.getAttribute('style')).toContain('0%');

      act(() => {
        handleCodingAgentInstallEvent('CodingAgentInstalled', { agent: 'claude-code', version: '2.1.336' });
      });
      expect(host.querySelector('.surface-title')?.textContent).toBe('Updated');
      expect(host.querySelector('.coding-agent-update-done')?.textContent).toBe('v2.1.336');
      expect(host.querySelector('.coding-agent-update-done .coding-agent-update-done-icon')).not.toBeNull();
      expect(host.querySelector('.coding-agent-update-progress-done')).not.toBeNull();
    } finally {
      anchor.remove();
    }
  });

  it('keeps Updates title and shows the failed row when one agent succeeds and another fails', () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      const cc = makeStatus({ agent: 'claude-code', state: 'installing', update_pending: false });
      const codex = makeStatus({
        agent: 'codex',
        state: 'installing',
        installed_version: '0.172.0',
        latest_version: '0.174.0',
        update_pending: false,
      });
      codingAgentUpdates.value = { status: 'loaded', data: [cc, codex] };
      codingAgentUpdatesAnchor.value = anchor;
      handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });
      handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'codex', updating: true });
      handleCodingAgentInstallEvent('CodingAgentInstalled', { agent: 'codex', version: '0.174.0' });
      handleCodingAgentInstallEvent('CodingAgentInstallFailed', { agent: 'claude-code', error: 'checksum mismatch' });

      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      expect(host.querySelector('.surface-title')?.textContent).toBe('Updates');
      expect(host.querySelector('.coding-agent-update-error')?.textContent).toBe('checksum mismatch');
      expect(host.querySelector('.coding-agent-update-done')?.textContent).toBe('v0.174.0');
    } finally {
      anchor.remove();
    }
  });

  it('renders a progress bar and omits the disabled Installing button in Settings', () => {
    const claudeEntry = AGENT_CATALOG.find((a) => a.id === 'claude-code')!;
    const cc = makeStatus({ agent: 'claude-code', state: 'installing' });
    handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });
    handleCodingAgentInstallEvent('CodingAgentDownloadProgressed', {
      agent: 'claude-code',
      downloaded_bytes: 172_000_000,
      total_bytes: 410_000_000,
    });

    render(<ManagedAgentBinaryRow agent={claudeEntry} status={cc} />, host);
    expect(host.querySelector('.managed-progress-track')).not.toBeNull();
    expect(host.textContent).toContain('Updating');
    expect(host.textContent).toContain('42%');
    expect(host.querySelector('.progress-bar-fill')?.getAttribute('style')).toContain('42%');
    expect(host.querySelector('.managed-binary-actions')).toBeNull();

    act(() => {
      handleCodingAgentInstallEvent('CodingAgentDownloadProgressed', {
        agent: 'claude-code',
        downloaded_bytes: 410_000_000,
        total_bytes: 410_000_000,
      });
    });
    expect(host.textContent).toContain('Verifying');
    expect(host.querySelector('.progress-bar-indeterminate')).not.toBeNull();
  });

  it('uses a rotating DisclosureChevron and non-flex-gap wrapper for the binary override toggle', () => {
    const piEntry = AGENT_CATALOG.find((a) => a.id === 'pi')!;
    const status = makeStatus({ agent: 'pi', state: 'installed', update_pending: false });
    render(<ManagedAgentBinaryRow agent={piEntry} status={status} />, host);

    const toggle = host.querySelector<HTMLButtonElement>('.managed-binary-disclosure');
    expect(toggle).not.toBeNull();
    expect(toggle!.classList.contains('settings-disclosure-toggle')).toBe(true);
    expect(toggle!.getAttribute('type')).toBe('button');
    expect(toggle!.getAttribute('aria-expanded')).toBe('false');
    expect(toggle!.querySelector('.disclosure-chevron svg')).not.toBeNull();
    expect(toggle!.querySelector('.disclosure-chevron')?.getAttribute('data-open')).toBe('false');
    expect(toggle!.textContent?.trim()).toBe('Use my own pi binary');

    act(() => {
      toggle!.click();
    });
    expect(toggle!.getAttribute('aria-expanded')).toBe('true');
    expect(toggle!.querySelector('.disclosure-chevron')?.getAttribute('data-open')).toBe('true');
    const disclosure = host.querySelector('.disclosure');
    expect(disclosure).not.toBeNull();
    expect(disclosure!.parentElement?.classList.contains('managed-binary-override')).toBe(true);
    expect(disclosure!.parentElement?.classList.contains('managed-binary-info')).toBe(false);
  });

  it('uses singular Skip/Update without per-row actions when one update is pending', () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      codingAgentUpdates.value = { status: 'loaded', data: [makeStatus({ agent: 'claude-code' })] };
      codingAgentUpdatesAnchor.value = anchor;

      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      const headerButtons = Array.from(host.querySelectorAll('.surface-head button')).map((b) => b.textContent?.trim());
      expect(headerButtons).toEqual(['Skip', 'Update']);
      expect(host.querySelector('.coding-agent-update-row-actions')).toBeNull();
    } finally {
      anchor.remove();
    }
  });

  it('uses Skip all/Update all and per-row Skip/Update actions when multiple updates are pending', async () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      const cc = makeStatus({ agent: 'claude-code', latest_version: '2.1.336' });
      const codex = makeStatus({
        agent: 'codex',
        installed_version: '0.172.0',
        latest_version: '0.174.0',
      });
      codingAgentUpdates.value = { status: 'loaded', data: [cc, codex] };
      codingAgentUpdatesAnchor.value = anchor;

      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      const headerButtons = Array.from(host.querySelectorAll('.surface-head button')).map((b) => b.textContent?.trim());
      expect(headerButtons).toEqual(['Skip all', 'Update all']);
      expect(host.querySelectorAll('.coding-agent-update-row-actions')).toHaveLength(2);

      const skipClaude = host.querySelector<HTMLButtonElement>('button[aria-label="Skip Claude Code"]');
      const updateCodex = host.querySelector<HTMLButtonElement>('button[aria-label="Update Codex"]');
      expect(skipClaude).not.toBeNull();
      expect(updateCodex).not.toBeNull();
      expect(skipClaude!.classList.contains('row-icon')).toBe(true);
      expect(updateCodex!.classList.contains('row-icon')).toBe(true);

      getCodingAgentUpdatesMock.mockResolvedValueOnce([cc, codex]);
      await act(async () => {
        updateCodex!.click();
        await new Promise((r) => setTimeout(r, 0));
      });
      expect(installCodingAgentUpdatesMock).toHaveBeenCalledWith([{ agent: 'codex', version: '0.174.0' }]);

      getCodingAgentUpdatesMock.mockResolvedValueOnce([{ ...cc, skipped: true }, codex]);
      await act(async () => {
        const skipButton = host.querySelector<HTMLButtonElement>('button[aria-label="Skip Claude Code"]')!;
        skipButton.focus();
        skipButton.click();
        await new Promise((r) => setTimeout(r, 0));
      });
      expect(skipCodingAgentUpdatesMock).toHaveBeenCalledWith([{ agent: 'claude-code', version: '2.1.336' }]);
      expect(Array.from(host.querySelectorAll('.surface-head button')).map((b) => b.textContent?.trim())).toEqual(['Skip', 'Update']);
      expect(host.querySelector('.coding-agent-update-row-actions')).toBeNull();
      const dialog = host.querySelector<HTMLElement>('[role="dialog"]');
      expect(dialog?.contains(document.activeElement)).toBe(true);
    } finally {
      anchor.remove();
    }
  });

  it.each([false, true])('never skips a withdrawal replacement (mixed: %s)', async (mixed) => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      const rollback = { ...makeStatus({ latest_version: '2.1.330' }), rollback: true };
      const ordinary = makeStatus({ agent: 'codex', latest_version: '0.174.0' });
      const data = mixed ? [rollback, ordinary] : [rollback];
      codingAgentUpdates.value = { status: 'loaded', data };
      codingAgentUpdatesAnchor.value = anchor;
      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      expect(host.querySelector('[aria-label="Skip Claude Code"]')).toBeNull();
      const buttons = [...host.querySelectorAll<HTMLButtonElement>('.surface-head button')];
      expect(buttons.map((button) => button.textContent)).toEqual(mixed ? ['Skip', 'Update all'] : ['Update']);
      if (mixed) {
        getCodingAgentUpdatesMock.mockResolvedValueOnce(data);
        await act(async () => {
          buttons[0].click();
          await new Promise((resolve) => setTimeout(resolve, 0));
        });
        expect(skipCodingAgentUpdatesMock).toHaveBeenCalledExactlyOnceWith([{ agent: 'codex', version: '0.174.0' }]);
      }
      await act(async () => {
        const currentButtons = [...host.querySelectorAll<HTMLButtonElement>('.surface-head button')];
        currentButtons[currentButtons.length - 1].click();
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
      expect(installCodingAgentUpdatesMock).toHaveBeenCalledExactlyOnceWith(
        data.map((row) => ({ agent: row.agent, version: row.latest_version })),
      );
    } finally {
      anchor.remove();
    }
  });

  it('opens Coding agent settings and closes the popover from the footer link', () => {
    const anchor = document.createElement('button');
    document.body.appendChild(anchor);
    try {
      codingAgentUpdates.value = { status: 'loaded', data: [makeStatus({ agent: 'claude-code' })] };
      codingAgentUpdatesAnchor.value = anchor;

      render(<CodingAgentUpdatesPopover anchor={anchor} />, host);
      const link = host.querySelector<HTMLButtonElement>('.coding-agent-updates-settings-link');
      expect(link?.textContent?.trim()).toBe('Coding agent settings');

      act(() => {
        link!.click();
      });
      expect(codingAgentUpdatesAnchor.value).toBeNull();
      expect(openSettingsSubviewMock).toHaveBeenCalledWith('coding-agents');
    } finally {
      anchor.remove();
    }
  });

  it('CodingAgentUpdatesSlot skips connecting, treats null providers as unrestricted, and ignores identical provider arrays', async () => {
    const prevStatus = connectionStatus.value;
    const prevProviders = configuredProviders.value;
    try {
      connectionStatus.value = 'connecting';
      configuredProviders.value = null;
      getCodingAgentUpdatesMock.mockClear();

      await act(async () => {
        render(<CodingAgentUpdatesSlot />, host);
      });
      expect(getCodingAgentUpdatesMock).not.toHaveBeenCalled();

      await act(async () => {
        connectionStatus.value = 'connected';
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(1);

      await act(async () => {
        codingAgentUpdatesRevision.value++;
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(2);

      await act(async () => {
        configuredProviders.value = ['anthropic'];
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(3);

      await act(async () => {
        configuredProviders.value = ['anthropic'];
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(3);

      await act(async () => {
        configuredProviders.value = ['anthropic', 'openai'];
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(4);
    } finally {
      render(null, host);
      connectionStatus.value = prevStatus;
      configuredProviders.value = prevProviders;
    }
  });

  it('CodingAgentUpdatesSlot retries across repeated timed-out provider readiness probes and stops once ready', async () => {
    vi.useFakeTimers();
    const prevStatus = connectionStatus.value;
    const prevProviders = configuredProviders.value;
    try {
      connectionStatus.value = 'connected';
      configuredProviders.value = ['openai'];
      getCodingAgentUpdatesMock.mockReset();
      const timedOut = [
        makeStatus({
          agent: 'pi',
          state: 'installed',
          update_pending: false,
          provider_missing: true,
          check_error: 'Checking Pi provider readiness timed out',
        }),
      ];
      getCodingAgentUpdatesMock
        .mockResolvedValueOnce(timedOut)
        .mockResolvedValueOnce(timedOut)
        .mockResolvedValueOnce([
          makeStatus({
            agent: 'pi',
            state: 'installed',
            update_pending: false,
            provider_missing: false,
            check_error: null,
          }),
        ]);

      await act(async () => {
        render(<CodingAgentUpdatesSlot />, host);
      });
      await act(async () => {
        await Promise.resolve();
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(1);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(2500);
      });
      await act(async () => {
        await Promise.resolve();
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(2);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(2500);
      });
      await act(async () => {
        await Promise.resolve();
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(3);

      await act(async () => {
        configuredProviders.value = ['openai'];
        await vi.advanceTimersByTimeAsync(5000);
      });
      expect(getCodingAgentUpdatesMock).toHaveBeenCalledTimes(3);
    } finally {
      render(null, host);
      connectionStatus.value = prevStatus;
      configuredProviders.value = prevProviders;
      vi.useRealTimers();
    }
  });
});
