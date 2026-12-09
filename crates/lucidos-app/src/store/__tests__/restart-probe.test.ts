import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { engineRestarting, engineStartedAt, RESTART_PROBE_INTERVAL_MS, CONNECTION_POLL_INTERVAL_MS } from '../store';

const mockCheckHealth = vi.fn();
vi.mock('../../api/client', () => ({
  checkHealth: (...args: unknown[]) => mockCheckHealth(...args),
  API_BASE: 'http://localhost:3000',
  API: 'http://localhost:3000/api/v1',
}));
vi.mock('../actions/thread-stream', () => ({
  connectThreadEvents: vi.fn(),
  disconnectThreadEvents: vi.fn(),
  reviveThreadEvents: vi.fn(),
}));
vi.mock('../actions/thread-loading', () => ({
  loadAllThreads: vi.fn().mockResolvedValue(undefined),
  refreshThreadEvents: vi.fn().mockResolvedValue(true),
  loadThreadEvents: vi.fn().mockResolvedValue(undefined),
  retryStaleOpenThreadEvents: vi.fn().mockReturnValue(false),
  clearThreadFetchGuards: vi.fn(),
  markLoadedThreadsStale: vi.fn(),
}));
vi.mock('../actions/chat-changes', async () => ({
  ...(await vi.importActual<object>('../actions/chat-changes')),
  refreshChangesState: vi.fn(),
}));
vi.mock('../actions/notifications', () => ({ loadUnreadNotifications: vi.fn() }));
vi.mock('../actions/releaseNotices', () => ({ loadReleaseNotices: vi.fn() }));

const { startRestartProbe } = await import('../actions/connection');

const unreachable = { status: 'failed', error: 'Failed to fetch' };

let stopProbe: () => void;

beforeEach(() => {
  vi.useFakeTimers();
  mockCheckHealth.mockReset();
  mockCheckHealth.mockResolvedValue(unreachable);
  engineRestarting.value = false;
  engineStartedAt.value = null;
  stopProbe = startRestartProbe();
});

afterEach(() => {
  stopProbe();
  engineRestarting.value = false;
  vi.useRealTimers();
});

describe('restart probe', () => {
  it('stays silent while no restart is in flight', async () => {
    await vi.advanceTimersByTimeAsync(CONNECTION_POLL_INTERVAL_MS);
    expect(mockCheckHealth).not.toHaveBeenCalled();
  });

  it('reads /health on its short cadence while a restart is in flight, then stops', async () => {
    expect(RESTART_PROBE_INTERVAL_MS).toBeLessThan(CONNECTION_POLL_INTERVAL_MS);
    engineRestarting.value = true;

    await vi.advanceTimersByTimeAsync(RESTART_PROBE_INTERVAL_MS * 4);
    expect(mockCheckHealth).toHaveBeenCalledTimes(4);

    engineRestarting.value = false;
    await vi.advanceTimersByTimeAsync(RESTART_PROBE_INTERVAL_MS * 4);
    expect(mockCheckHealth).toHaveBeenCalledTimes(4);
  });

  it('ends the restart as soon as the new engine answers', async () => {
    engineStartedAt.value = '2026-03-20T06:00:00Z';
    engineRestarting.value = true;
    mockCheckHealth.mockResolvedValue({
      status: 'loaded',
      data: { workspace: 'test', workspace_path: '/tmp', started_at: '2026-03-20T07:00:00Z' },
    });

    await vi.advanceTimersByTimeAsync(RESTART_PROBE_INTERVAL_MS);
    expect(engineRestarting.value).toBe(false);
  });
});
