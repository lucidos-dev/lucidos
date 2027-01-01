import { describe, it, expect, beforeEach, vi } from 'vitest';
import { signal } from '@preact/signals-core';

const backupProgress = signal<{ phase: string; progress: number; total: number } | null>(null);
const lastSuccessfulBackup = signal<{ status: 'not-loaded' } | { status: 'loaded'; data: { at: string | null; stale: boolean; configured: boolean; overdue: boolean; overdue_at: string | null } }>({ status: 'not-loaded' });
const backupStatusVersion = signal(0);
const backupRecipientVersion = signal(0);
const recommendedCleanupProgress = signal<{ done: number; total: number } | null>(null);
const diskUsageVersion = signal(0);
const showToast = vi.fn();
const dismissToast = vi.fn();
const openBackupSettings = vi.fn();

vi.mock('../store', () => ({
  threadMap: signal(new Map()),
  focusedThreadId: signal<string | null>(null),
  promptFootprintVersion: signal(0),
  changes: signal([]),
  appliedChanges: signal([]),
  changesHasMore: signal(false),
  updateAvailable: signal(false),
  applyingChangeIds: signal(new Set()),
  applyingNowThreadIds: signal(new Map()),
  generatedTitleIds: new Set(),
  codingAgentSessionVersion: signal(0),
  memoryRebuildProgress: signal(null),
  backupProgress,
  lastSuccessfulBackup,
  backupStatusVersion,
  backupPreferencesVersion: signal(0),
  backupRecipientVersion,
  recommendedCleanupProgress,
  diskUsageVersion,
  recoveryProgress: signal(null),
  panelOverlay: signal(null),
  showConfirm: vi.fn(),
  showToast,
  dismissToast,
  repoSource: signal(null),
}));

vi.mock('../../api/client', () => ({ API_BASE: '', API: '/api/v1', postMcpConsent: vi.fn() }));
vi.mock('../thread-events', () => ({
  handleEvent: vi.fn(),
  isChannelDefiningEvent: vi.fn(() => false),
  makeOptimisticThreadState: vi.fn(),
  modeToInitiator: vi.fn(),
  PENDING_TITLE_PLACEHOLDER: '',
}));
vi.mock('./notifications', () => ({ handleNotificationSSE: vi.fn() }));
vi.mock('./chat-changes', () => ({ addRestartGroup: vi.fn() }));
vi.mock('./preferences', () => ({ loadPreferences: vi.fn() }));
vi.mock('./artifacts', () => ({
  loadArtifacts: vi.fn(),
  openFilePreview: vi.fn(),
  openUrl: vi.fn(),
  normalizeDataPath: vi.fn(),
}));
vi.mock('./triggers', () => ({ navigateToTrigger: vi.fn() }));
vi.mock('./apps', () => ({ refreshAppUI: vi.fn(), captureAppUI: vi.fn(), openAppById: vi.fn() }));
vi.mock('./wipPreview', () => ({ clearWipIfMatches: vi.fn() }));
vi.mock('./credentials', () => ({ openCredentialRequest: vi.fn() }));
vi.mock('./menu', () => ({
  setActiveMenu: vi.fn(),
  switchMenuItem: vi.fn(),
  openSettingsSubview: vi.fn(),
  openBackupSettings,
}));
vi.mock('./navigation', () => ({ pushNavState: vi.fn(), replaceNavState: vi.fn() }));
vi.mock('./push', () => ({ setDevicePushEnabled: vi.fn() }));
vi.mock('./devices', () => ({ getDeviceId: vi.fn() }));
vi.mock('./threads', () => ({ focusThread: vi.fn() }));
vi.mock('./repositories', () => ({ refreshRepoView: vi.fn(), openEncodedRepoFilePreview: vi.fn(() => false) }));
vi.mock('./entityReferences', () => ({
  processSSEForReferences: vi.fn(),
  refreshLlmConfigured: vi.fn(),
  PROVIDER_PREFERENCE_KEYS: new Set(['opencode_free_enabled', 'provider_enabled_openai']),
}));
vi.mock('./thread-loading', () => ({
  loadAllThreads: vi.fn(async () => {}),
  refreshThreadEvents: vi.fn(async () => {}),
}));

const { handleGlobalEvent } = await import('./thread-sync');

describe('handleGlobalEvent — Backup terminal events', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    backupProgress.value = { phase: 'encrypting', progress: 60, total: 100 };
    lastSuccessfulBackup.value = { status: 'not-loaded' };
    backupStatusVersion.value = 0;
  });

  it('BackupCompleted clears progress, clears an overdue verdict, toasts once, and bumps the status version', () => {
    lastSuccessfulBackup.value = {
      status: 'loaded',
      data: { at: '2026-11-01T09:00:00Z', stale: true, configured: true, overdue: true, overdue_at: '2026-11-08T09:00:00Z' },
    };
    handleGlobalEvent('BackupCompleted', {
      filename: 'lucidos-backup-myws-20260504-090000.enc',
      size_bytes: 927_401_289,
    });

    expect(backupProgress.value).toBeNull();
    expect(lastSuccessfulBackup.value).toMatchObject({
      status: 'loaded',
      data: { overdue: false, overdue_at: null },
    });
    expect(backupStatusVersion.value).toBe(1);
    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      'Backup created: lucidos-backup-myws-20260504-090000.enc (884 MB)',
      'success',
    );
  });

  it('keeps a follow-up backup visible after the first reaches 100%', () => {
    vi.useFakeTimers();
    try {
      handleGlobalEvent('BackupProgress', { phase: 'uploading', progress: 100, total: 100 });
      expect(backupProgress.value).toEqual({ phase: 'uploading', progress: 100, total: 100 });
      handleGlobalEvent('BackupCompleted', {});
      handleGlobalEvent('BackupProgress', { phase: 'encrypting', progress: 1, total: 100 });
      vi.advanceTimersByTime(2_000);
      expect(backupProgress.value).toEqual({ phase: 'encrypting', progress: 1, total: 100 });
    } finally {
      vi.useRealTimers();
    }
  });

  it('BackupFailed clears progress, toasts the error, and bumps the status version', () => {
    handleGlobalEvent('BackupFailed', {
      error: 'Token refresh failed (invalid_grant)',
    });

    expect(backupProgress.value).toBeNull();
    expect(backupStatusVersion.value).toBe(1);
    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      'Backup failed: Token refresh failed (invalid_grant)',
      'error',
      expect.objectContaining({ key: 'backup-failed', onClick: expect.any(Function) }),
    );
  });

  it('BackupFailed with no error field falls back to "Unknown error"', () => {
    handleGlobalEvent('BackupFailed', {});

    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      'Backup failed: Unknown error',
      'error',
      expect.objectContaining({ key: 'backup-failed' }),
    );
  });

  it('tapping the BackupFailed toast dismisses it and opens the Backup page', () => {
    handleGlobalEvent('BackupFailed', { error: 'Google Drive is full' });

    const opts = showToast.mock.calls[0][2] as { onClick: () => void };
    opts.onClick();

    expect(dismissToast).toHaveBeenCalledExactlyOnceWith('backup-failed');
    expect(openBackupSettings).toHaveBeenCalledOnce();
  });
});

describe('handleGlobalEvent: the recommended cleanup', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    recommendedCleanupProgress.value = null;
    diskUsageVersion.value = 0;
  });

  it('RecommendedCleanupStarted shows a running pass before its count is known', () => {
    handleGlobalEvent('RecommendedCleanupStarted', {});
    expect(recommendedCleanupProgress.value).toEqual({ done: 0, total: 0 });
    expect(showToast).not.toHaveBeenCalled();
  });

  it('RecommendedCleanupProgress moves the bar', () => {
    handleGlobalEvent('RecommendedCleanupStarted', {});
    handleGlobalEvent('RecommendedCleanupProgress', { done: 12, total: 105 });
    expect(recommendedCleanupProgress.value).toEqual({ done: 12, total: 105 });
  });

  it('RecommendedCleanupCompleted ends the pass, toasts what it freed, and re-reads the page', () => {
    recommendedCleanupProgress.value = { done: 105, total: 105 };
    handleGlobalEvent('RecommendedCleanupCompleted', {
      removed_count: 86,
      cleaned_count: 1,
      freed_bytes: 79_300_000_000,
    });

    expect(recommendedCleanupProgress.value).toBeNull();
    expect(diskUsageVersion.value).toBe(1);
    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      'Freed 73.9 GB: removed 86 finished worktrees and cleared build artifacts in 1 worktree',
      'success',
    );
  });

  it('RecommendedCleanupFailed ends the pass, toasts the error, and re-reads the page', () => {
    recommendedCleanupProgress.value = { done: 3, total: 105 };
    handleGlobalEvent('RecommendedCleanupFailed', { error: 'The recommended cleanup stopped: panic' });

    expect(recommendedCleanupProgress.value).toBeNull();
    expect(diskUsageVersion.value).toBe(1);
    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      'Cleanup failed: The recommended cleanup stopped: panic',
      'error',
    );
  });
});

describe('handleGlobalEvent: ProxyConfigRejected', () => {
  beforeEach(() => vi.clearAllMocks());

  it('names every refused provider and its reason', () => {
    handleGlobalEvent('ProxyConfigRejected', {
      rejected: [
        { provider: 'jira', reason: "provider 'jira': auth uses the removed legacy shape" },
        { provider: 'binance', reason: 'unknown variant `md5`' },
      ],
    });

    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      "Proxy config problem, jira: provider 'jira': auth uses the removed legacy shape; "
      + 'binance: unknown variant `md5`',
      'error',
      expect.objectContaining({ key: 'proxy-config-rejected', showWhileUnavailable: true }),
    );
  });

  it('reads a null provider as the file itself', () => {
    handleGlobalEvent('ProxyConfigRejected', {
      rejected: [{ provider: null, reason: 'is not usable: expected value at line 1' }],
    });

    expect(showToast).toHaveBeenCalledExactlyOnceWith(
      'Proxy config problem, data/config/apis.json: is not usable: expected value at line 1',
      'error',
      expect.objectContaining({ key: 'proxy-config-rejected' }),
    );
  });

  it('says nothing when the list is empty or absent', () => {
    handleGlobalEvent('ProxyConfigRejected', { rejected: [] });
    handleGlobalEvent('ProxyConfigRejected', {});
    expect(showToast).not.toHaveBeenCalled();
  });
});

describe('handleGlobalEvent: BackupRecipientSet', () => {
  it('bumps the recipient version, so the Backup page re-reads its key status', () => {
    backupRecipientVersion.value = 0;
    backupStatusVersion.value = 0;
    handleGlobalEvent('BackupRecipientSet', { recipient: 'age1example', own_key: false });
    expect(backupRecipientVersion.value).toBe(1);
    expect(backupStatusVersion.value).toBe(0);
  });
});
