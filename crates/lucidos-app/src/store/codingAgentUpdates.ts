import { computed, signal } from '@preact/signals';
import {
  getCodingAgentUpdates,
  installCodingAgent as install,
  installCodingAgentUpdates as installAll,
  type CodingAgentUpdateStatus,
  type CodingAgentVersion,
} from '../api/client/settings';
import type { CodingAgent } from '../api/types';
import { gapClearedProgress, gapRefreshedVersion } from './eventGap';
import { piInstallProgress } from './piInstall';
import { loadedOr, toFailed, type Loadable } from './types';

export interface AgentInstallProgress {
  downloaded: number;
  total: number | null;
  updating?: boolean;
}

export interface ProgressView {
  label: 'Downloading' | 'Updating' | 'Verifying';
  percent: number | null;
  indeterminate: boolean;
}

export const codingAgentUpdates = signal<Loadable<CodingAgentUpdateStatus[]>>({ status: 'not-loaded' });
export const codingAgentUpdatesRevision = gapRefreshedVersion();
export const codingAgentUpdatesAnchor = signal<HTMLButtonElement | null>(null);

const upstreamProgress = gapClearedProgress<Partial<Record<CodingAgent, AgentInstallProgress>>>();
const installingHere = signal<Partial<Record<CodingAgent, { updating: boolean }>>>({});
const recentlyInstalled = signal<Partial<Record<CodingAgent, string>>>({});
let request = 0;

export async function refreshCodingAgentUpdates(): Promise<void> {
  const id = ++request;
  if (codingAgentUpdates.peek().status === 'not-loaded') {
    codingAgentUpdates.value = { status: 'loading' };
  }
  try {
    const data = await getCodingAgentUpdates();
    if (id === request) codingAgentUpdates.value = { status: 'loaded', data };
  } catch (error) {
    if (id === request) codingAgentUpdates.value = toFailed(error);
  }
}

export function updateAgentProgress(agent: CodingAgent, progress: AgentInstallProgress | null): void {
  const next = { ...upstreamProgress.peek() };
  if (progress) next[agent] = progress;
  else delete next[agent];
  upstreamProgress.value = next;
}

function clearInstallingHere(agent: CodingAgent): void {
  if (!(agent in installingHere.peek())) return;
  const next = { ...installingHere.peek() };
  delete next[agent];
  installingHere.value = next;
}

export function clearRecentlyInstalled(agent?: CodingAgent): void {
  const current = recentlyInstalled.peek();
  if (agent === undefined) {
    if (Object.keys(current).length > 0) recentlyInstalled.value = {};
    return;
  }
  if (!(agent in current)) return;
  const next = { ...current };
  delete next[agent];
  recentlyInstalled.value = next;
}

export function recentlyInstalledVersion(agent: CodingAgent): string | null {
  return recentlyInstalled.value[agent] ?? null;
}

export function agentProgress(agent: CodingAgent): AgentInstallProgress | null {
  return agent === 'pi' ? piInstallProgress.value : upstreamProgress.value?.[agent] ?? null;
}

export function agentInstalling(status: CodingAgentUpdateStatus): boolean {
  return status.state === 'installing' || status.agent in installingHere.value ||
    agentProgress(status.agent) !== null;
}

export function agentIsUpdating(status: CodingAgentUpdateStatus): boolean {
  return agentProgress(status.agent)?.updating
    ?? installingHere.value[status.agent]?.updating
    ?? false;
}

export function formatAgentProgress(
  progress: AgentInstallProgress | null,
  fallbackTotal: number | null | undefined,
  updatingHint = false,
  startedLocally = false,
): ProgressView {
  const verb = (progress?.updating ?? updatingHint) ? 'Updating' : 'Downloading';
  const rawTotal = progress?.total ?? fallbackTotal ?? null;
  const total = rawTotal !== null && rawTotal > 0 ? rawTotal : null;
  if (!progress) {
    return { label: verb, percent: null, indeterminate: !startedLocally };
  }
  if (progress.downloaded <= 0) {
    return { label: verb, percent: null, indeterminate: false };
  }
  if (total !== null && progress.downloaded >= total) {
    return { label: 'Verifying', percent: null, indeterminate: true };
  }
  if (total !== null) {
    const percent = Math.min(99, Math.round((progress.downloaded / total) * 100));
    return { label: verb, percent, indeterminate: false };
  }
  return { label: verb, percent: null, indeterminate: true };
}

export function agentProgressView(status: CodingAgentUpdateStatus): ProgressView {
  const local = installingHere.value[status.agent];
  return formatAgentProgress(
    agentProgress(status.agent),
    status.archive_size_bytes,
    local?.updating ?? false,
    local !== undefined,
  );
}

export const visibleCodingAgentUpdates = computed(() =>
  loadedOr(codingAgentUpdates.value, []).filter((status) =>
    agentInstalling(status)
    || status.agent in recentlyInstalled.value
    || (status.update_pending && !status.skipped),
  ),
);

export const codingAgentUpdatesRunning = computed(() => visibleCodingAgentUpdates.value.some(agentInstalling));

export function offerFrom(status: CodingAgentUpdateStatus): CodingAgentVersion[] {
  return status.update_pending && !status.skipped && status.latest_version
    ? [{ agent: status.agent, version: status.latest_version }]
    : [];
}

async function showInstall(
  targets: readonly { agent: CodingAgent; updating: boolean }[],
  run: () => Promise<void>,
): Promise<void> {
  const next = { ...installingHere.peek() };
  for (const { agent, updating } of targets) {
    next[agent] = { updating };
    clearRecentlyInstalled(agent);
  }
  installingHere.value = next;
  try {
    await run();
  } finally {
    const active = { ...installingHere.peek() };
    for (const { agent } of targets) delete active[agent];
    installingHere.value = active;
    await refreshCodingAgentUpdates();
  }
}

function patchAgentStatus(agent: CodingAgent, patch: Partial<CodingAgentUpdateStatus>): void {
  const current = codingAgentUpdates.peek();
  if (current.status !== 'loaded') return;
  let changed = false;
  const data = current.data.map((row) => {
    if (row.agent !== agent) return row;
    changed = true;
    return { ...row, ...patch };
  });
  if (!changed) return;
  request++;
  codingAgentUpdates.value = { status: 'loaded', data };
}

export function requestAgentInstall(agent: CodingAgent, version?: string, updating = false): Promise<void> {
  return showInstall([{ agent, updating }], () => install(agent, version));
}

export function requestAgentUpdates(versions: CodingAgentVersion[]): Promise<void> {
  const rows = loadedOr(codingAgentUpdates.peek(), []);
  return showInstall(
    versions.map(({ agent }) => {
      const row = rows.find((status) => status.agent === agent);
      return { agent, updating: row ? row.update_pending && row.source === 'managed' : true };
    }),
    () => installAll(versions),
  );
}

export function handleCodingAgentInstallEvent(type: string, data: Record<string, unknown>): void {
  const agent = data.agent;
  if (agent !== 'claude-code' && agent !== 'codex' && agent !== 'pi') return;
  if (type === 'CodingAgentInstallStarted') {
    clearRecentlyInstalled(agent);
    if (agent !== 'pi') {
      updateAgentProgress(agent, { downloaded: 0, total: null, updating: data.updating === true });
    }
  } else if (type === 'CodingAgentDownloadProgressed') {
    if (agent === 'pi' || typeof data.downloaded_bytes !== 'number') return;
    updateAgentProgress(agent, {
      downloaded: data.downloaded_bytes,
      total: typeof data.total_bytes === 'number' ? data.total_bytes : null,
      updating: upstreamProgress.peek()?.[agent]?.updating ?? installingHere.peek()[agent]?.updating,
    });
    return;
  } else {
    if (agent !== 'pi') updateAgentProgress(agent, null);
    clearInstallingHere(agent);
    if (type === 'CodingAgentInstalled') {
      const version = typeof data.version === 'string' ? data.version : null;
      patchAgentStatus(agent, {
        state: 'installed',
        source: 'managed',
        update_pending: false,
        last_error: null,
        ...(version ? { installed_version: version } : {}),
      });
      if (version) {
        const keepVisible = codingAgentUpdatesAnchor.peek() !== null
          || Object.keys(installingHere.peek()).length > 0
          || Object.keys(upstreamProgress.peek() ?? {}).length > 0
          || piInstallProgress.peek() !== null;
        if (keepVisible) {
          recentlyInstalled.value = { ...recentlyInstalled.peek(), [agent]: version };
        }
      }
    } else if (type === 'CodingAgentInstallFailed') {
      const row = loadedOr(codingAgentUpdates.peek(), []).find((status) => status.agent === agent);
      const restorePending = Boolean(
        row?.installed_version && row.source !== 'override'
        && row.latest_version && row.latest_version !== row.installed_version && !row.skipped,
      );
      patchAgentStatus(agent, {
        state: row?.installed_version ? 'installed' : 'not-installed',
        ...(restorePending ? { update_pending: true } : {}),
        ...(typeof data.error === 'string' ? { last_error: data.error } : {}),
      });
    } else if (type === 'CodingAgentRemoved') {
      clearRecentlyInstalled(agent);
    }
  }
  codingAgentUpdatesRevision.value++;
}
