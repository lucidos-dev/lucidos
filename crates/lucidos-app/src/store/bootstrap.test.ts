// @ts-expect-error: Node APIs available at runtime via Vitest, no @types/node in project
import { readFileSync } from 'node:fs';
// @ts-expect-error: same
import { dirname, join } from 'node:path';
// @ts-expect-error: same
import { fileURLToPath } from 'node:url';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { BootstrapRead, BootstrapSliceKey, BootstrapSnapshot } from '../api/client/bootstrap';

const fetchBootstrap = vi.hoisted(() => vi.fn<(etag: string | null) => Promise<BootstrapRead>>());
vi.mock('../api/client/bootstrap', () => ({ fetchBootstrap }));

import { requestBootstrap } from './bootstrap';
import { bootstrapSlices } from './bootstrapSlices';

const BOOTSTRAP_SLICES = bootstrapSlices();
import * as store from './store';
import { triggers, webhookIngress } from './store';
import { embeddingModelStatus } from './backgroundActivity';
import { spendCapHolds } from './actions/spendCapHolds';
import { devices } from './actions/devices';
import { users } from './actions/users';

const EVERY_SLICE: Record<BootstrapSliceKey, true> = {
  preferences: true, unread_notifications: true, reader_devices: true, users: true, pinned_apps: true,
  apps: true, chat_models: true, intelligence_ladder: true, spend_cap_holds: true,
  last_successful_backup: true, release_notices: true, embedding_model_status: true,
  webhook_ingress: true, webhook_refusals: true, installed_plugins: true, plugin_catalog: true,
  triggers: true, historical_triggers: true, trigger_groups: true, thread_queue: true,
  repositories: true, filter_facets: true, devices: true, changes_state: true,
  engine_version_status: true,
};

function snapshotWith(slices: Partial<BootstrapSnapshot>): BootstrapSnapshot {
  const failed = Object.fromEntries(Object.keys(EVERY_SLICE).map(
    (key) => [key, { error: { message: `${key} is down`, http_code: 503 } }],
  ));
  return { ...failed, ...slices } as BootstrapSnapshot;
}

beforeEach(() => {
  fetchBootstrap.mockReset();
  users.value = { status: 'not-loaded' };
  devices.value = { status: 'not-loaded' };
  triggers.value = { status: 'not-loaded' };
  webhookIngress.value = { status: 'not-loaded' };
});

describe('the slice table', () => {
  it('has a row with an apply, a fail and a loader for every slice of the snapshot', () => {
    expect(Object.keys(BOOTSTRAP_SLICES).sort()).toEqual(Object.keys(EVERY_SLICE).sort());
    for (const entry of Object.values(BOOTSTRAP_SLICES)) {
      expect(typeof entry.slice.begin).toBe('function');
      expect(typeof entry.slice.apply).toBe('function');
      expect(typeof entry.slice.fail).toBe('function');
      expect(typeof entry.load).toBe('function');
    }
  });

  it('applies preferences first, because the engine version slice waits on them', () => {
    expect(Object.keys(BOOTSTRAP_SLICES)[0]).toBe('preferences');
  });

  it('names only an earlier row as the slice a loader runs after', () => {
    const keys = Object.keys(BOOTSTRAP_SLICES);
    for (const [index, entry] of Object.values(BOOTSTRAP_SLICES).entries()) {
      if (entry.after !== undefined) expect(keys.slice(0, index)).toContain(entry.after);
    }
  });
});

describe('a snapshot applied to the store', () => {
  it('loads a data slice and fails an error slice with its own HTTP code', async () => {
    fetchBootstrap.mockResolvedValue({
      kind: 'snapshot',
      etag: 'W/"1"',
      snapshot: snapshotWith({
        users: { data: { users: [], you: null, team: false } },
        triggers: { data: { triggers: [] } },
        devices: { error: { message: 'devices table is locked', http_code: 500 } },
      }),
    });

    await requestBootstrap();

    expect(users.value).toEqual({ status: 'loaded', data: { users: [], you: null, team: false } });
    expect(triggers.value).toEqual({ status: 'loaded', data: [] });
    expect(devices.value).toEqual({ status: 'failed', error: 'devices table is locked', httpCode: 500 });
  });

  it.each(['transport', 'per-slice'] as const)('keeps a full snapshot after %s failure', async (failure) => {
    const snapshot = {
      preferences: { data: { preferences: { 'theme-mode': 'dark' } } },
      unread_notifications: { data: { notifications: [], unread_count: 0, has_more: false } },
      reader_devices: { data: { devices: ['device'] } },
      users: { data: { users: [], you: null, team: false } },
      pinned_apps: { data: { entries: [] } },
      apps: { data: [] },
      chat_models: { data: { models: [] } },
      intelligence_ladder: { data: {
        surface: 'chat', source: 'default', estimated: '', customised: false, climbs: false,
        shipped_rungs: [], rungs: [], default_rung: null, reference: null, long_prompt_share: null,
      } },
      spend_cap_holds: { data: [] },
      last_successful_backup: { data: { at: null, stale: false, configured: false, overdue: false, overdue_at: null } },
      release_notices: { data: { releases: [], owed_through: null, action_prompt: null } },
      embedding_model_status: { data: { model_id: 'embedding-test', load_state: { kind: 'ready' } } },
      webhook_ingress: { data: { degraded: null, unverified: false } },
      webhook_refusals: { data: { refusing: [] } },
      installed_plugins: { data: { plugins: [] } },
      plugin_catalog: { data: { marketplaces: [], plugins: [], errors: [], scanned_at: null, scanning: false, scan_error: null } },
      triggers: { data: { triggers: [] } },
      historical_triggers: { data: { triggers: [] } },
      trigger_groups: { data: { groups: [] } },
      thread_queue: { data: { entries: [], policy: {
        max_concurrent_total: 10, max_concurrent_event_trigger: 2, max_concurrent_cron: 2,
        max_concurrent_sub_thread: 2, max_concurrent_coding_agent: 2, max_concurrent_per_trigger: 2,
        max_queued_per_trigger: 2, reserved_background: 1, max_event_trigger_depth: 2,
        max_concurrent_children_per_thread: 2, overflow: 'drop-oldest',
      } } },
      repositories: { data: [] },
      filter_facets: { data: { triggers: [], repos: [], apps: [] } },
      devices: { data: { devices: [] } },
      changes_state: { data: {
        pending: [], applied: [], total_pending: 0, restart_required: false, restart_groups: [],
        client_update_available: false, has_more_applied: false, apply_all_in_progress: false,
      } },
      engine_version_status: { data: { build_id: 'test', packaged: false, build_state: 'building', update_available: false } },
    } satisfies BootstrapSnapshot;
    fetchBootstrap.mockResolvedValueOnce({ kind: 'snapshot', etag: 'W/"full"', snapshot });
    await requestBootstrap();

    const loaded = {
      preferences: store.preferences, unread: store.servedUnreadNotifications, readerDevices: store.readerDevices,
      users, pinnedApps: store.pinnedApps, appsList: store.appsList, chatModels: store.chatModels,
      chatLadder: store.chatLadder, spendCapHolds, backup: store.lastSuccessfulBackup,
      releases: store.releaseNoticeView, webhookIngress, refusals: store.webhookRefusals,
      installedPlugins: store.installedPlugins, catalog: store.marketplaceCatalog, triggers,
      historicalTriggers: store.historicalTriggers, groups: store.triggerGroups, queue: store.threadQueue,
      repositories: store.repositories, facets: store.filterFacets, devices,
      changes: store.changes, appliedChanges: store.appliedChanges, setAsideChanges: store.setAsideChanges,
    };
    const before = Object.entries(loaded).map(([name, signal]) => {
      expect(signal.value.status, name).toBe('loaded');
      return { name, signal, value: signal.value };
    });
    expect(embeddingModelStatus.value).toEqual(snapshot.embedding_model_status.data);
    expect(store.engineBuilding.value).toBe(true);

    if (failure === 'transport') fetchBootstrap.mockRejectedValueOnce(new Error('connection lost'));
    else fetchBootstrap.mockResolvedValueOnce({ kind: 'snapshot', etag: 'W/"errors"', snapshot: snapshotWith({}) });
    await requestBootstrap();

    for (const { name, signal, value } of before) expect(signal.value, name).toBe(value);
    expect(embeddingModelStatus.value).toEqual(snapshot.embedding_model_status.data);
    expect(store.engineBuilding.value).toBe(true);
  });

  it('keeps what a slice already showed when its re-read fails, where its loader does', async () => {
    const standing = { status: 'loaded' as const, data: { ingress: { outage: null }, receivedAt: 1 } };
    webhookIngress.value = standing as unknown as typeof webhookIngress.value;
    fetchBootstrap.mockResolvedValue({ kind: 'snapshot', etag: null, snapshot: snapshotWith({}) });

    await requestBootstrap();

    expect(webhookIngress.value).toBe(standing);
    expect(users.value).toEqual({ status: 'failed', error: 'users is down', httpCode: 503 });
  });
});

describe('bootstrap remains an in-memory read', () => {
  const dir = dirname(fileURLToPath(import.meta.url));
  const read = (path: string) => readFileSync(join(dir, path), 'utf8');

  it.each(['bootstrap.ts', 'bootstrapSlices.ts', 'bootstrapRequester.ts', 'bootstrapSliceLoads.ts', '../api/client/bootstrap.ts'])(
    'does not persist snapshot data or ETags from %s', (path) => {
      expect(read(path)).not.toMatch(/\b(?:localStorage|sessionStorage|indexedDB)\b/);
    },
  );

  it.each([
    ['startup.ts', 1], ['resumeWatch.ts', 2], ['pageStartup.ts', 2], ['actions/connection.ts', 1], ['actions/thread-sync.ts', 0],
    ['actions/thread-loading.ts', 0], ['actions/thread-list-refresh.ts', 0],
    ['backgroundChecks.ts', 0], ['deferredBackgroundChecks.ts', 0], ['engineVersionStatus.ts', 0],
  ] as const)('adds no poll or wake listener to %s', (path, existing) => {
    expect(read(path).match(/\b(?:setInterval|runInterval|pageInterval)\s*\(|\baddEventListener\(\s*['"](?:focus|visibilitychange)['"]/g) ?? [])
      .toHaveLength(existing);
  });
});
