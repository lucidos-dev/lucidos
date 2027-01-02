import { AGENT_CATALOG, type AgentCatalogEntry } from '@lucidos/agent-catalog';
import { AgentBinaryPath } from './AgentBinaryPath';
import { useEffect, useState } from 'preact/hooks';
import { getCodingAgentBinaries, setPreference } from '../../api/client';
import { checkCodingAgentUpdates, type CodingAgentUpdateStatus } from '../../api/client/settings';
import { PREF_CODING_AGENT_AUTO_UPDATE } from '@lucidos/preference-catalog';
import { codingAgentUpdates, refreshCodingAgentUpdates } from '../../store/codingAgentUpdates';
import { preferences, scaledDurationMs } from '../../store/store';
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
import { ReloadIcon } from '../shared/icons';
import { runTimeout } from '../../store/workspaceRun';

export const OK_OUTCOME_HOLD_MS = 4000;
const OK_OUTCOME_FADE_MS = 200;
const OK_OUTCOME_FADE_SLACK_MS = 50;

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

export interface CheckOutcome {
  tone: 'ok' | 'info' | 'error';
  text: string;
}

const agentName = (id: string) => AGENT_CATALOG.find((agent) => agent.id === id)?.displayName ?? id;

export function checkOutcome(rows: readonly CodingAgentUpdateStatus[]): CheckOutcome {
  const installing = rows.filter((row) => row.state === 'installing');
  if (installing.length === 1) {
    return { tone: 'info', text: `Installing ${agentName(installing[0]!.agent)}` };
  }
  if (installing.length > 1) return { tone: 'info', text: `Installing ${installing.length} agents` };
  const offers = rows.filter((row) => row.update_pending && row.latest_version);
  if (offers.length === 1) {
    return { tone: 'info', text: `${agentName(offers[0]!.agent)} v${offers[0]!.latest_version} available` };
  }
  if (offers.length > 1) return { tone: 'info', text: `${offers.length} updates available` };
  const noted = rows.filter((row) => row.state === 'installed' && row.check_error);
  if (noted.length === 1) {
    return { tone: 'info', text: `Check finished with a note for ${agentName(noted[0]!.agent)}` };
  }
  if (noted.length > 1) return { tone: 'info', text: `Check finished with notes for ${noted.length} agents` };
  return { tone: 'ok', text: 'All up to date' };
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
  const [checkResult, setCheckResult] = useState<'checked' | { failed: string } | null>(null);
  const [outcomeFading, setOutcomeFading] = useState(false);
  const prefs = preferences.value;
  const checking = waiting === 'check';
  const outcome: CheckOutcome | null = checking || checkResult === null ? null
    : checkResult !== 'checked' ? { tone: 'error', text: `Could not check: ${checkResult.failed}` }
    : managed.status === 'loaded' ? checkOutcome(managed.data)
    : null;
  const isOkOutcome = outcome?.tone === 'ok';

  useEffect(() => {
    if (!isOkOutcome) {
      setOutcomeFading(false);
      return;
    }
    let clearTimer: ReturnType<typeof setTimeout> | undefined;
    const holdTimer = runTimeout(() => {
      setOutcomeFading(true);
      clearTimer = runTimeout(() => {
        setCheckResult(null);
        setOutcomeFading(false);
      }, scaledDurationMs(OK_OUTCOME_FADE_MS) + OK_OUTCOME_FADE_SLACK_MS);
    }, OK_OUTCOME_HOLD_MS);
    return () => {
      clearTimeout(holdTimer);
      if (clearTimer !== undefined) clearTimeout(clearTimer);
    };
  }, [isOkOutcome, checkResult]);

  useEffect(() => {
    if (codingAgentUpdates.peek().status === 'not-loaded') void refreshCodingAgentUpdates();
  }, []);
  usePanelRefresh('coding agent binaries', async () => {
    reviseUnmanaged((n) => n + 1);
    await refreshCodingAgentUpdates();
  });

  async function check() {
    setError(null);
    setCheckResult(null);
    setOutcomeFading(false);
    setWaiting('check');
    try {
      await checkCodingAgentUpdates();
      await refreshCodingAgentUpdates();
      setCheckResult('checked');
    } catch (failure) {
      setCheckResult({ failed: errorDetail(failure) });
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
          {managed.status === 'loaded' && MANAGED_BINARY_AGENTS.map((agent) => (
            <ManagedAgentBinaryRow key={agent.id} agent={agent}
              status={managed.data.find((status) => status.agent === agent.id)} />
          ))}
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
      <div class="list-row-actions managed-binary-actions managed-binary-check">
        <button class="action-btn managed-binary-check-btn" disabled={waiting !== null} aria-busy={checking}
          onClick={() => void check()}>
          <span class="managed-binary-check-icon" aria-hidden="true">
            {checking ? <span class="mini-spinner" /> : <ReloadIcon />}
          </span>
          <span>Check for updates</span>
        </button>
        <span role="status" data-role="check-outcome" data-fading={outcomeFading ? 'true' : undefined}
          class={`managed-binary-check-outcome${outcome ? ` managed-binary-check-${outcome.tone}` : ''}`}>
          {checking ? <span class="visually-hidden">Checking for updates…</span> : outcome?.text}
        </span>
      </div>
      {error && <div class="list-row-details list-row-details-prose error-text" role="alert">{error}</div>}
    </div>
  );
}
