import { AGENT_CATALOG, type AgentCatalogEntry } from '@lucidos/agent-catalog';
import { AgentBinaryPath } from './AgentBinaryPath';
import { PiBinaryRow } from './PiBinaryRow';
import { useEffect, useState } from 'preact/hooks';
import { getCodingAgentBinaries, setPreference } from '../../api/client';
import { checkCodingAgentUpdates } from '../../api/client/settings';
import { PREF_CODING_AGENT_AUTO_UPDATE } from '@lucidos/preference-catalog';
import { codingAgentUpdates, refreshCodingAgentUpdates } from '../../store/codingAgentUpdates';
import { preferences } from '../../store/store';
import { loadPreferences } from '../../store/actions/preferences';
import { errorDetail } from '../../utils/errorDetail';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { ManagedAgentBinaryRow } from './ManagedAgentBinaryRow';
import type { AgentBinariesResponse, AgentBinaryStatus } from '../../api/types';
import { useLoadableFetch } from '../../hooks/useLoadableFetch';
import { usePanelRefresh } from '../../hooks/usePanelRefresh';
import { LoadableError } from '../shared/LoadableError';
import { Explainer } from '../shared/Explainer';
import { LoadingFade } from '../shared/LoadingFade';
import { ListSkeletonOf, SkText } from '../shared/Skeleton';

export const UNMANAGED_BINARY_AGENTS: readonly AgentCatalogEntry[] = AGENT_CATALOG.filter(
  (agent) => !agent.capabilities.supports_managed_install,
);

export const MANAGED_BINARY_AGENTS: readonly AgentCatalogEntry[] = AGENT_CATALOG.filter(
  (agent) => agent.capabilities.supports_managed_install,
);

type UnmanagedBinaryKey = keyof AgentBinariesResponse;

export function binaryStatusLine(s: AgentBinaryStatus, binary: string): string {
  switch (s.source) {
    case 'managed':
      return 'Managed by Lucidos';
    case 'override':
      return s.valid ? 'Configured' : (s.error ?? `Configured path ${s.path} is invalid`);
    case 'detected':
      return 'Auto-detected';
    case 'path':
      return 'Found on PATH';
    case 'not-found':
      return `Not found: install ${binary} or set a path below`;
  }
}

export function binaryVersionLabel(s: AgentBinaryStatus): string {
  return s.version ? `v${s.version}` : '';
}

export function storedOverride(s: AgentBinaryStatus): string {
  return s.source === 'override' ? (s.path ?? '') : '';
}

function AgentRow({
  agent,
  status,
  onChanged = () => {},
}: {
  agent: AgentCatalogEntry;
  status?: AgentBinaryStatus;
  onChanged?: () => void;
}) {
  const broken = status?.source === 'override' && !status.valid;
  const missing = status?.source === 'not-found';
  const version = status ? binaryVersionLabel(status) : '';
  return (
    <div class="list-row repo-add-form">
      <div class="list-row-info" style={{ gap: '0.5rem' }}>
        <div class="title">{agent.displayName}</div>
        {status ? (
          <div
            class={`list-row-details${broken || missing ? ' error-text' : ''}`}
            data-role="agent-binary-status"
          >
            {version && <span data-role="agent-binary-version">{version}</span>}
            <span>{binaryStatusLine(status, agent.binaryName)}</span>
          </div>
        ) : <SkText class="list-row-details" as="div" w="9rem" />}
        <AgentBinaryPath pref={agent.prefs.binaryPath} label={agent.displayName}
          stored={status ? storedOverride(status) : ''}
          placeholder={status?.path ?? `/path/to/${agent.binaryName}`} onChanged={onChanged} />
      </div>
    </div>
  );
}

export function CodingAgentBinariesSection() {
  const managed = codingAgentUpdates.value;
  const showLoading = useDelayedLoading(managed);
  const [unmanagedRevision, reviseUnmanaged] = useState(0);
  const { loadable: unmanaged } = useLoadableFetch(
    () => UNMANAGED_BINARY_AGENTS.length ? getCodingAgentBinaries() : Promise.resolve(null),
    [unmanagedRevision], { keepLoadedWhileRefetching: true },
  );
  const [waiting, setWaiting] = useState<'check' | 'save' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const prefs = preferences.value;

  useEffect(() => {
    if (codingAgentUpdates.peek().status === 'not-loaded') void refreshCodingAgentUpdates();
  }, []);
  usePanelRefresh('coding agent binaries', async () => {
    reviseUnmanaged((n) => n + 1);
    await refreshCodingAgentUpdates();
  });

  async function check() {
    setError(null);
    setWaiting('check');
    try {
      await checkCodingAgentUpdates();
      await refreshCodingAgentUpdates();
    } catch (failure) {
      setError(errorDetail(failure));
    } finally {
      setWaiting(null);
    }
  }

  async function toggle(value: boolean) {
    setError(null);
    setWaiting('save');
    try {
      await setPreference(PREF_CODING_AGENT_AUTO_UPDATE.key, String(value));
      await loadPreferences();
    } catch (failure) {
      setError(errorDetail(failure));
    } finally {
      setWaiting(null);
    }
  }

  return (
    <div class="settings-section">
      <div class="settings-section-title" data-search-anchor="coding-agents:binaries">
        Binaries
        <Explainer title="Binaries">
          <p>Install coding agents so new sessions can use them. Existing installations are detected automatically. Use a custom path to select a specific binary.</p>
        </Explainer>
      </div>
      {managed.status === 'failed' && <LoadableError noun="coding agent binaries" error={managed.error} />}
      <LoadingFade showSkeleton={showLoading} skeleton={
        <ListSkeletonOf count={AGENT_CATALOG.length} containerClass="list-rows"
          row={(i) => <ManagedAgentBinaryRow agent={AGENT_CATALOG[i]!} />} />
      }>
        <div class="list-rows">
          {unmanaged.status === 'failed' && <LoadableError noun="external coding agent binaries" error={unmanaged.error} />}
          {unmanaged.status === 'loaded' && unmanaged.data && UNMANAGED_BINARY_AGENTS.map((agent) =>
            <AgentRow key={agent.id} agent={agent} status={unmanaged.data?.[agent.statusKey as UnmanagedBinaryKey]}
              onChanged={() => reviseUnmanaged((n) => n + 1)} />,
          )}
          {managed.status === 'loaded' && MANAGED_BINARY_AGENTS.map((agent) => {
            if (agent.id === 'pi') return <PiBinaryRow key={agent.id} agent={agent} refresh={unmanagedRevision} />;
            return <ManagedAgentBinaryRow key={agent.id} agent={agent}
              status={managed.data.find((status) => status.agent === agent.id)} />;
          })}
        </div>
      </LoadingFade>
      <div class="settings-row">
        <span class="settings-row-label">
          Auto-update managed coding agents
          <Explainer title="Auto-update managed coding agents">
            <p>Download newer releases of the coding agents Lucidos already manages. New sessions use the new version.</p>
          </Explainer>
        </span>
        <label class="toggle-switch">
          <input type="checkbox" aria-label="Auto-update managed coding agents"
            disabled={prefs.status !== 'loaded' || waiting !== null}
            checked={prefs.status === 'loaded' && prefs.data[PREF_CODING_AGENT_AUTO_UPDATE.key] === 'true'}
            onChange={(event) => void toggle(event.currentTarget.checked)} />
          <span class="toggle-slider" />
        </label>
      </div>
      <div class="list-row-actions pi-binary-actions">
        <button class="action-btn" disabled={waiting !== null} onClick={() => void check()}>
          {waiting === 'check' ? 'Checking…' : 'Check for updates'}
        </button>
      </div>
      {error && <div class="list-row-details list-row-details-prose error-text" role="alert">{error}</div>}
    </div>
  );
}
