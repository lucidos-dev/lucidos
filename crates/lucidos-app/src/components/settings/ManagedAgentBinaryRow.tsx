import type { AgentCatalogEntry } from '@lucidos/agent-catalog';
import type { ComponentChildren } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { removeCodingAgent, type CodingAgentUpdateStatus } from '../../api/client/settings';
import {
  agentInstalling, agentProgressView, refreshCodingAgentUpdates, requestAgentInstall,
  type ProgressView,
} from '../../store/codingAgentUpdates';
import { errorDetail } from '../../utils/errorDetail';
import { Disclosure } from '../shared/Disclosure';
import { progressFillWidth } from '../shared/progressBar';
import { SkText } from '../shared/Skeleton';
import { AgentBinaryPath } from './AgentBinaryPath';

export function ManagedAgentProgress({ view, dataRole }: {
  view: ProgressView;
  dataRole?: string;
}) {
  return (
    <div class="managed-progress-track" data-role={dataRole} role="status">
      <div class="managed-progress-head">
        <span>{view.label}</span>
        {view.percent !== null && <span>{view.percent}%</span>}
      </div>
      <div class={`progress-bar${view.indeterminate ? ' managed-progress-bar-indeterminate' : ''}`}>
        <div
          key={view.indeterminate ? 'indeterminate' : 'determinate'}
          class="progress-bar-fill"
          style={view.indeterminate ? undefined : { width: progressFillWidth((view.percent ?? 0) / 100) }}
        />
      </div>
    </div>
  );
}

export function ManagedBinaryRowFrame({ agent, details, actions, children }: {
  agent: AgentCatalogEntry;
  details?: ComponentChildren;
  actions?: ComponentChildren;
  children?: ComponentChildren;
}) {
  return (
    <div class="list-row repo-add-form pi-binary-row"
      data-role={agent.id === 'pi' ? 'pi-binary-row' : 'managed-binary-row'}
      data-search-anchor={`coding-agents:${agent.id}`}>
      <div class="list-row-info pi-binary-info">
        <div class="pi-binary-head">
          <div class="pi-binary-head-info">
            <div class="title">{agent.displayName}</div>
            {details}
          </div>
          {actions}
        </div>
        {children}
      </div>
    </div>
  );
}

export function BinaryPathDisclosure({ name, open, onToggle, children }: {
  name: string;
  open: boolean;
  onToggle: () => void;
  children: ComponentChildren;
}) {
  return <>
    <button class="pi-binary-disclosure" aria-expanded={open} onClick={onToggle}>
      <span aria-hidden="true">{open ? '⌄' : '›'}</span> Use my own {name} binary
    </button>
    <Disclosure open={open}>{children}</Disclosure>
  </>;
}

export function ManagedAgentBinaryRow({ agent, status }: {
  agent: AgentCatalogEntry;
  status?: CodingAgentUpdateStatus;
}) {
  if (!status) {
    return <ManagedBinaryRowFrame agent={agent} details={<SkText class="list-row-details" as="div" w="9rem" />} />;
  }
  return <UpstreamBinaryControls agent={agent} status={status} />;
}

function UpstreamBinaryControls({ agent, status }: {
  agent: AgentCatalogEntry;
  status: CodingAgentUpdateStatus;
}) {
  const [open, setOpen] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const override = status.source === 'override';
  const managed = status.source === 'managed';
  const installing = agentInstalling(status);
  const installed = status.state === 'installed';
  const available = status.state !== 'unavailable-on-this-platform';
  const brokenOverride = override && !!status.last_error;
  useEffect(() => {
    if (brokenOverride) setOpen(true);
  }, [brokenOverride]);

  async function change(remove: boolean) {
    setError(null);
    try {
      if (remove) {
        setRemoving(true);
        try { await removeCodingAgent(status.agent); }
        finally { await refreshCodingAgentUpdates(); setRemoving(false); }
      } else {
        await requestAgentInstall(
          status.agent,
          status.update_pending ? status.latest_version ?? undefined : undefined,
          status.update_pending && managed,
        );
      }
    } catch (failure) {
      setError(errorDetail(failure));
    }
  }

  const problem = error ?? status.last_error;
  const useManaged = !override && available && (!managed || !installed || status.update_pending);
  const installLabel = problem ? 'Retry'
    : status.update_pending && managed ? 'Update'
    : installed && !managed ? 'Switch to managed'
    : 'Install';
  const details = [
    status.installed_version ? `v${status.installed_version}` : null,
    override ? 'Unmanaged binary'
      : !available ? 'Unavailable on this platform'
      : installed ? managed ? 'Managed by Lucidos' : 'Auto-detected'
      : 'Not installed',
    status.update_pending && status.latest_version ? `v${status.latest_version} available` : null,
  ];

  return (
    <ManagedBinaryRowFrame
      agent={agent}
      details={!installing && (
        <div class="list-row-details" role="status">
          {details.map((detail) => detail && <span key={detail}>{detail}</span>)}
        </div>
      )}
      actions={!installing && (
        <div class="list-row-actions pi-binary-actions">
          {managed && (
            <button class="action-btn action-btn-danger" disabled={removing} onClick={() => void change(true)}>
              {removing ? 'Removing…' : 'Remove'}
            </button>
          )}
          {useManaged && (
            <button class="action-btn action-btn-confirm" disabled={removing} onClick={() => void change(false)}>
              {installLabel}
            </button>
          )}
        </div>
      )}
    >
      {installing && <ManagedAgentProgress view={agentProgressView(status)} />}
      {!installing && (problem ?? status.check_error) && (
        <div class="list-row-details list-row-details-prose error-text" role="alert">
          {problem ?? status.check_error}
        </div>
      )}
      <BinaryPathDisclosure name={agent.binaryName} open={open} onToggle={() => setOpen(!open)}>
        <AgentBinaryPath pref={agent.prefs.binaryPath} label={agent.displayName}
          stored={override ? status.path ?? '' : ''} placeholder={`/path/to/${agent.binaryName}`}
          onChanged={() => { setError(null); void refreshCodingAgentUpdates(); }} />
      </BinaryPathDisclosure>
    </ManagedBinaryRowFrame>
  );
}
