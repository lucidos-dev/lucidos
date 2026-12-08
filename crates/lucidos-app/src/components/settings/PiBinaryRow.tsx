import { AGENT_CATALOG, type AgentCatalogEntry } from '@lucidos/agent-catalog';
import { useEffect, useState } from 'preact/hooks';
import { getPreferences, installPi, removePi } from '../../api/client';
import { useLoadableFetch } from '../../hooks/useLoadableFetch';
import { usePiInstallStatus } from '../../hooks/usePiInstallStatus';
import { openProviderSettings } from '../../store/actions/menu';
import { piInstallProgress, piInstallRevision } from '../../store/piInstall';
import { errorDetail } from '../../utils/errorDetail';
import { LoadableError } from '../shared/LoadableError';
import { LoadingFade } from '../shared/LoadingFade';
import { ListSkeletonOf, SkText } from '../shared/Skeleton';
import { AgentBinaryPath } from './AgentBinaryPath';
import { BinaryPathDisclosure, ManagedAgentProgress, ManagedBinaryRowFrame } from './ManagedAgentBinaryRow';
import { codingAgentUpdatesRevision, formatAgentProgress } from '../../store/codingAgentUpdates';

function defaultManagedAgent(): AgentCatalogEntry {
  const entry = AGENT_CATALOG.find((candidate) => candidate.id === 'pi');
  if (!entry) throw new Error('AGENT_CATALOG has no Pi entry');
  return entry;
}
const DEFAULT_MANAGED_AGENT: AgentCatalogEntry = defaultManagedAgent();
const megabytes = (bytes: number) => Math.round(bytes / 1_000_000);

export function PiBinaryRow({
  agent = DEFAULT_MANAGED_AGENT,
  refresh = 0,
}: {
  agent?: AgentCatalogEntry;
  refresh?: number;
}) {
  const pathPref = agent.prefs.binaryPath;
  const revision = piInstallRevision.value;
  const progress = piInstallProgress.value;
  const { loadable, setLoadable, showLoading } = usePiInstallStatus(true, refresh);
  const [busy, setBusy] = useState<'install' | 'remove' | null>(null);
  const [error, setError] = useState<{ revision: number; message: string } | null>(null);
  const [open, setOpen] = useState(false);
  const status = loadable.status === 'loaded' ? loadable.data : null;
  const brokenOverride = status?.unmanaged === true && !status.path;
  useEffect(() => {
    if (brokenOverride) setOpen(true);
  }, [brokenOverride]);
  const installing = busy === 'install' || progress !== null || status?.state === 'installing';
  const readsStoredPath = open && status?.unmanaged === true;
  const { loadable: prefs } = useLoadableFetch(
    async () => readsStoredPath ? await getPreferences() : null,
    [readsStoredPath, revision],
    { keepLoadedWhileRefetching: true },
  );
  const storedPrefs = prefs.status === 'loaded' ? prefs.data : null;
  const stored = status?.unmanaged
    ? storedPrefs?.preferences[pathPref] ?? status.path ?? ''
    : '';

  async function change(operation: 'install' | 'remove') {
    setBusy(operation);
    setError(null);
    try {
      const data = operation === 'install' ? await installPi() : await removePi();
      setLoadable({ status: 'loaded', data });
    } catch (e) {
      setError({ revision: piInstallRevision.peek() + 1, message: errorDetail(e) });
    } finally {
      piInstallRevision.value++;
      codingAgentUpdatesRevision.value++;
      setBusy(null);
    }
  }

  const progressView = installing
    ? formatAgentProgress(progress, status?.archive_size_bytes, busy === 'install' && status?.update_pending === true, busy === 'install')
    : null;
  const reason = status?.last_error ?? (error?.revision === revision ? error.message : null);

  return (
    <LoadingFade showSkeleton={showLoading} skeleton={
      <ListSkeletonOf count={1} row={() => (
        <div class="list-row"><SkText as="div" w="9rem" /></div>
      )} />
    }>
    {(status || loadable.status === 'failed') && (
      <ManagedBinaryRowFrame
        agent={agent}
        details={
          loadable.status === 'failed'
            ? <LoadableError noun={`${agent.displayName} status`} error={loadable.error} />
            : !status
              ? <SkText class="list-row-details" as="div" w="9rem" />
              : progressView
                ? null
                : (
                  <div class="list-row-details" data-role="pi-install-status" role="status">
                    {status.state === 'provider-missing' ? `${agent.displayName} needs a configured provider`
                      : status.state === 'unavailable-on-this-platform' ? 'Unavailable on this platform'
                      : status.state === 'installed' ? (
                        <>
                          {status.installed_version && <span>v{status.installed_version}</span>}
                          <span>{status.unmanaged ? 'Unmanaged binary' : 'Managed by Lucidos'}</span>
                          {status.update_pending && <span>Updates to v{status.pinned_version} on the next {agent.displayName} turn</span>}
                        </>
                      ) : status.unmanaged ? 'Unmanaged binary' : [
                        'Not installed', `v${status.pinned_version}`,
                        status.archive_size_bytes === null ? null : `${megabytes(status.archive_size_bytes)} MB`,
                        status.source_host,
                      ].filter(Boolean).join(' · ')}
                  </div>
                )
        }
        actions={
          loadable.status !== 'failed' && status && !installing && (
            <div class="list-row-actions pi-binary-actions">
              {status.state === 'installed' && !status.unmanaged
                || status.state === 'provider-missing' && status.installed_version && !status.unmanaged
                ? <button class="action-btn action-btn-danger" disabled={busy !== null} onClick={() => void change('remove')}>Remove</button>
                : status.state === 'not-installed' && !status.unmanaged
                  ? <button class="action-btn action-btn-confirm" onClick={() => void change('install')}>{reason ? 'Retry' : 'Install'}</button>
                  : null}
              {status.state === 'installed' && !status.unmanaged && status.update_pending &&
                <button class="action-btn action-btn-confirm" disabled={busy !== null} onClick={() => void change('install')}>{reason ? 'Retry' : 'Update'}</button>}
              {status.state === 'provider-missing' && <button class="action-btn" onClick={() => openProviderSettings()}>Set up a provider</button>}
            </div>
          )
        }
      >
        {loadable.status !== 'failed' && status && progressView && (
          <ManagedAgentProgress view={progressView} dataRole="pi-install-status" />
        )}
        {loadable.status !== 'failed' && status && !installing && reason && (
          <div class="list-row-details error-text" role="alert">{reason}</div>
        )}
        <BinaryPathDisclosure name={agent.binaryName} open={open} onToggle={() => setOpen(!open)}>
          {prefs.status === 'failed' && <LoadableError noun={`${agent.displayName} binary path`} error={prefs.error} />}
          {(!status?.unmanaged || storedPrefs) && (
            <AgentBinaryPath pref={pathPref} label={agent.displayName} stored={stored}
              placeholder={`/path/to/${agent.binaryName}`} clearedToast={`${agent.displayName} path cleared. Lucidos manages ${agent.binaryName} again`}
              onChanged={() => { piInstallRevision.value++; }} />
          )}
        </BinaryPathDisclosure>
      </ManagedBinaryRowFrame>
    )}
    </LoadingFade>
  );
}
