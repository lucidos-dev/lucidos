import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CodingAgentUpdateStatus } from '../api/client/settings';

const installMock = vi.fn<() => Promise<void>>();
const installAllMock = vi.fn<() => Promise<void>>();
const getUpdatesMock = vi.fn<() => Promise<CodingAgentUpdateStatus[]>>();

vi.mock('../api/client/settings', () => ({
  getCodingAgentUpdates: () => getUpdatesMock(),
  installCodingAgent: () => installMock(),
  installCodingAgentUpdates: () => installAllMock(),
}));

import {
  agentInstalling,
  agentIsUpdating,
  agentProgressView,
  clearRecentlyInstalled,
  codingAgentUpdates,
  codingAgentUpdatesAnchor,
  formatAgentProgress,
  handleCodingAgentInstallEvent,
  recentlyInstalledVersion,
  requestAgentInstall,
  requestAgentUpdates,
  updateAgentProgress,
  visibleCodingAgentUpdates,
} from './codingAgentUpdates';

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
    rollback: false,
    provider_missing: false,
    last_error: null,
    check_error: null,
    ...overrides,
  };
}

describe('codingAgentUpdates progress state', () => {
  beforeEach(() => {
    installMock.mockReset();
    installAllMock.mockReset();
    getUpdatesMock.mockReset().mockResolvedValue([]);
    codingAgentUpdates.value = { status: 'not-loaded' };
    codingAgentUpdatesAnchor.value = null;
    updateAgentProgress('claude-code', null);
    updateAgentProgress('codex', null);
    clearRecentlyInstalled();
  });

  afterEach(() => {
    clearRecentlyInstalled();
    updateAgentProgress('claude-code', null);
    updateAgentProgress('codex', null);
  });

  it.each(['pi', 'copilot'] as const)('tracks the shared update events for %s', (agent) => {
    const row = makeStatus({ agent, provider_missing: true });
    codingAgentUpdates.value = { status: 'loaded', data: [row] };
    handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent, updating: true });
    handleCodingAgentInstallEvent('CodingAgentDownloadProgressed', {
      agent, downloaded_bytes: 50, total_bytes: 100,
    });
    expect(agentProgressView(row)).toEqual({ label: 'Updating', percent: 50, indeterminate: false });
    handleCodingAgentInstallEvent('CodingAgentInstalled', { agent, version: row.latest_version });
    expect(codingAgentUpdates.value).toEqual({
      status: 'loaded', data: [{ ...row, installed_version: row.latest_version, update_pending: false }],
    });
    expect(agentInstalling({ ...row, update_pending: false })).toBe(false);
  });

  it('formats connecting, determinate percent, verifying, and unknown-total phases', () => {
    expect(formatAgentProgress(null, 410_000_000, false)).toEqual({
      label: 'Downloading',
      percent: null,
      indeterminate: true,
    });
    expect(formatAgentProgress(null, 410_000_000, true)).toEqual({
      label: 'Updating',
      percent: null,
      indeterminate: true,
    });
    expect(formatAgentProgress(null, 410_000_000, true, true)).toEqual({
      label: 'Updating',
      percent: null,
      indeterminate: false,
    });
    expect(formatAgentProgress({ downloaded: 0, total: 410_000_000, updating: true }, null)).toEqual({
      label: 'Updating',
      percent: null,
      indeterminate: false,
    });
    expect(formatAgentProgress({ downloaded: 172_000_000, total: 410_000_000, updating: true }, null)).toEqual({
      label: 'Updating',
      percent: 42,
      indeterminate: false,
    });
    expect(formatAgentProgress({ downloaded: 409_999_999, total: 410_000_000, updating: true }, null)).toEqual({
      label: 'Updating',
      percent: 99,
      indeterminate: false,
    });
    expect(formatAgentProgress({ downloaded: 410_000_000, total: 410_000_000, updating: true }, null)).toEqual({
      label: 'Verifying',
      percent: null,
      indeterminate: true,
    });
    expect(formatAgentProgress({ downloaded: 5_000_000, total: null, updating: false }, null)).toEqual({
      label: 'Downloading',
      percent: null,
      indeterminate: true,
    });
  });

  it('keeps updating verb before CodingAgentInstallStarted arrives', async () => {
    let finish!: () => void;
    installMock.mockReturnValue(new Promise<void>((resolve) => { finish = resolve; }));
    const cc = makeStatus({ agent: 'claude-code' });
    codingAgentUpdates.value = { status: 'loaded', data: [cc] };

    const pending = requestAgentInstall('claude-code', '2.1.336', true);
    expect(agentInstalling(cc)).toBe(true);
    expect(agentIsUpdating(cc)).toBe(true);
    expect(agentProgressView(cc)).toEqual({
      label: 'Updating',
      percent: null,
      indeterminate: false,
    });

    finish();
    await pending;
  });

  it('marks the faster agent finished instead of reverting to Downloading during Update all', async () => {
    let finishBatch!: () => void;
    installAllMock.mockReturnValue(new Promise<void>((resolve) => { finishBatch = resolve; }));
    const cc = makeStatus({ agent: 'claude-code' });
    const codex = makeStatus({
      agent: 'codex',
      installed_version: '0.172.0',
      latest_version: '0.174.0',
      archive_size_bytes: 165_000_000,
    });
    codingAgentUpdates.value = { status: 'loaded', data: [cc, codex] };

    const pending = requestAgentUpdates([
      { agent: 'claude-code', version: '2.1.336' },
      { agent: 'codex', version: '0.174.0' },
    ]);

    handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });
    handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'codex', updating: true });
    codingAgentUpdates.value = {
      status: 'loaded',
      data: [
        { ...cc, state: 'installing' },
        { ...codex, state: 'installing' },
      ],
    };
    handleCodingAgentInstallEvent('CodingAgentDownloadProgressed', {
      agent: 'claude-code',
      downloaded_bytes: 172_000_000,
      total_bytes: 410_000_000,
    });

    handleCodingAgentInstallEvent('CodingAgentInstalled', { agent: 'codex', version: '0.174.0' });

    const rows = visibleCodingAgentUpdates.value;
    expect(rows.map((r) => r.agent)).toEqual(['claude-code', 'codex']);
    const codexRow = rows.find((r) => r.agent === 'codex')!;
    const ccRow = rows.find((r) => r.agent === 'claude-code')!;
    expect(agentInstalling(codexRow)).toBe(false);
    expect(codexRow.state).toBe('installed');
    expect(codexRow.installed_version).toBe('0.174.0');
    expect(recentlyInstalledVersion('codex')).toBe('0.174.0');
    expect(agentInstalling(ccRow)).toBe(true);
    expect(agentProgressView(ccRow)).toEqual({
      label: 'Updating',
      percent: 42,
      indeterminate: false,
    });

    finishBatch();
    await pending;
  });

  it('clears installing state immediately on CodingAgentInstallFailed before refetch', () => {
    const cc = makeStatus({ agent: 'claude-code', state: 'installing', update_pending: false });
    const codex = makeStatus({
      agent: 'codex',
      state: 'installing',
      source: 'not-found',
      installed_version: null,
      latest_version: '0.174.0',
      update_pending: false,
    });
    codingAgentUpdates.value = { status: 'loaded', data: [cc, codex] };
    handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'claude-code', updating: true });
    handleCodingAgentInstallEvent('CodingAgentInstallFailed', { agent: 'claude-code', error: 'checksum mismatch' });
    handleCodingAgentInstallEvent('CodingAgentInstallStarted', { agent: 'codex', updating: false });
    handleCodingAgentInstallEvent('CodingAgentInstallFailed', { agent: 'codex', error: 'network error' });

    const loaded = codingAgentUpdates.value;
    expect(loaded.status).toBe('loaded');
    if (loaded.status === 'loaded') {
      expect(agentInstalling(loaded.data[0])).toBe(false);
      expect(loaded.data[0].state).toBe('installed');
      expect(loaded.data[0].update_pending).toBe(true);
      expect(loaded.data[0].last_error).toBe('checksum mismatch');
      expect(loaded.data[1].state).toBe('not-installed');
      expect(loaded.data[1].update_pending).toBe(false);
      expect(loaded.data[1].last_error).toBe('network error');
    }
  });

  it('preserves rollback on CodingAgentInstallFailed and clears it on CodingAgentInstalled', () => {
    const rollback = makeStatus({
      agent: 'claude-code',
      state: 'installing',
      installed_version: '2.1.331',
      latest_version: '2.1.330',
      update_pending: false,
      rollback: true,
    });
    codingAgentUpdates.value = { status: 'loaded', data: [rollback] };
    handleCodingAgentInstallEvent('CodingAgentInstallFailed', {
      agent: 'claude-code',
      error: 'checksum mismatch',
    });
    let loaded = codingAgentUpdates.value;
    expect(loaded.status).toBe('loaded');
    if (loaded.status === 'loaded') {
      expect(loaded.data[0].state).toBe('installed');
      expect(loaded.data[0].update_pending).toBe(true);
      expect(loaded.data[0].rollback).toBe(true);
    }

    handleCodingAgentInstallEvent('CodingAgentInstalled', {
      agent: 'claude-code',
      version: '2.1.330',
    });
    loaded = codingAgentUpdates.value;
    expect(loaded.status).toBe('loaded');
    if (loaded.status === 'loaded') {
      expect(loaded.data[0].update_pending).toBe(false);
      expect(loaded.data[0].rollback).toBe(false);
    }
  });

  it('uses Downloading before CodingAgentInstallStarted when Update all switches an auto-detected binary', async () => {
    let finishBatch!: () => void;
    installAllMock.mockReturnValue(new Promise<void>((resolve) => { finishBatch = resolve; }));
    const autoDetected = makeStatus({ agent: 'claude-code', source: 'detected', update_pending: true });
    const managed = makeStatus({ agent: 'codex', source: 'managed', update_pending: true });
    codingAgentUpdates.value = { status: 'loaded', data: [autoDetected, managed] };

    const pending = requestAgentUpdates([
      { agent: 'claude-code', version: '2.1.336' },
      { agent: 'codex', version: '0.174.0' },
    ]);

    expect(agentIsUpdating(autoDetected)).toBe(false);
    expect(agentProgressView(autoDetected)).toEqual({
      label: 'Downloading',
      percent: null,
      indeterminate: false,
    });
    expect(agentIsUpdating(managed)).toBe(true);
    expect(agentProgressView(managed)).toEqual({
      label: 'Updating',
      percent: null,
      indeterminate: false,
    });

    finishBatch();
    await pending;
  });
});
