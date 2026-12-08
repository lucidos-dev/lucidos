// @vitest-environment jsdom
import { AGENT_CATALOG } from '@lucidos/agent-catalog';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CodingAgentUpdateStatus } from '../../../api/client/settings';

vi.mock('../../../api/client/settings', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../api/client/settings')>();
  return {
    ...actual,
    getCodingAgentUpdates: vi.fn().mockResolvedValue([]),
    installCodingAgent: vi.fn().mockResolvedValue(undefined),
    installCodingAgentUpdates: vi.fn().mockResolvedValue(undefined),
    skipCodingAgentUpdates: vi.fn().mockResolvedValue(undefined),
    removeCodingAgent: vi.fn().mockResolvedValue(undefined),
  };
});

import {
  clearRecentlyInstalled,
  codingAgentUpdates,
  codingAgentUpdatesAnchor,
  handleCodingAgentInstallEvent,
  updateAgentProgress,
} from '../../../store/codingAgentUpdates';
import { ManagedAgentBinaryRow } from '../../settings/ManagedAgentBinaryRow';
import { CodingAgentUpdatesButton } from '../CodingAgentUpdatesButton';
import { CodingAgentUpdatesPopover } from '../CodingAgentUpdatesPopover';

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
  it('hides the numeric badge on the header button while updates are running', () => {
    const cc = makeStatus({ agent: 'claude-code' });
    codingAgentUpdates.value = { status: 'loaded', data: [cc] };
    render(<CodingAgentUpdatesButton />, host);
    expect(host.querySelector('.coding-agent-updates-badge')?.textContent).toBe('1');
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
      expect(host.querySelector('.managed-progress-bar-indeterminate')).toBeNull();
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
    expect(host.querySelector('.pi-binary-actions')).toBeNull();

    act(() => {
      handleCodingAgentInstallEvent('CodingAgentDownloadProgressed', {
        agent: 'claude-code',
        downloaded_bytes: 410_000_000,
        total_bytes: 410_000_000,
      });
    });
    expect(host.textContent).toContain('Verifying');
    expect(host.querySelector('.managed-progress-bar-indeterminate')).not.toBeNull();
  });
});
