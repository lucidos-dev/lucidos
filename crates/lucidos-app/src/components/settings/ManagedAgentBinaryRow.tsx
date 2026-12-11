import type { AgentCatalogEntry } from '@lucidos/agent-catalog';
import type { ComponentChildren } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { removeCodingAgent, type CodingAgentUpdateStatus } from '../../api/client/settings';
import {
  agentInstalling, agentProgressView, refreshCodingAgentUpdates, requestAgentInstall,
  type ProgressView,
} from '../../store/codingAgentUpdates';
import { openProviderBlock, openProviderSettings } from '../../store/actions/menu';
import { errorDetail } from '../../utils/errorDetail';
import { Disclosure } from '../shared/Disclosure';
import { DisclosureChevron } from '../shared/DisclosureChevron';
import { progressFillWidth } from '../shared/progressBar';
import { SkText } from '../shared/Skeleton';
import { AgentBinaryPath } from './AgentBinaryPath';

function ManagedAgentProgress({ view }: { view: ProgressView }) {
  return (
    <div class="managed-progress-track" role="status">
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

function ManagedBinaryRowFrame({ agent, details, actions, children }: {
  agent: AgentCatalogEntry;
  details?: ComponentChildren;
  actions?: ComponentChildren;
  children?: ComponentChildren;
}) {
  return (
    <div class="list-row repo-add-form managed-binary-row"
      data-search-anchor={`coding-agents:${agent.id}`}>
      <div class="list-row-info managed-binary-info">
        <div class="managed-binary-head">
          <div class="managed-binary-head-info">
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

function BinaryPathDisclosure({ name, open, onToggle, children }: {
  name: string;
  open: boolean;
  onToggle: () => void;
  children: ComponentChildren;
}) {
  return (
    <div class="managed-binary-override">
      <button type="button" class="settings-disclosure-toggle managed-binary-disclosure" aria-expanded={open} onClick={onToggle}>
        <DisclosureChevron open={open} /> Use my own {name} binary
      </button>
      <Disclosure open={open} bodyClass="managed-binary-override-body">{children}</Disclosure>
    </div>
  );
}

export function ManagedAgentBinaryRow({ agent, status }: {
  agent: AgentCatalogEntry;
  status?: CodingAgentUpdateStatus;
}) {
  if (!status) {
    return <ManagedBinaryRowFrame agent={agent} details={<SkText class="list-row-details" as="div" w="9rem" />} />;
  }
  return <ManagedBinaryControls agent={agent} status={status} />;
}

function ManagedBinaryControls({ agent, status }: {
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
  const providerSetup = status.provider_missing && (agent.id === 'copilot' ? {
    hint: 'Copilot needs GitHub Copilot sign-in',
    label: 'Sign in to GitHub Copilot',
    open: () => openProviderBlock('github-copilot'),
  } : agent.id === 'pi' ? {
    hint: 'Pi needs a configured provider',
    label: 'Set up a provider',
    open: () => openProviderSettings(),
  } : null);
  const details = [
    status.installed_version ? `v${status.installed_version}` : null,
    override ? 'Unmanaged binary'
      : !available ? 'Unavailable on this platform'
      : installed ? managed ? 'Managed by Lucidos' : status.source === 'path' ? 'Found on PATH' : 'Auto-detected'
      : 'Not installed',
    status.update_pending && status.latest_version ? `v${status.latest_version} available` : null,
    providerSetup ? providerSetup.hint : null,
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
        <div class="list-row-actions managed-binary-actions">
          {managed && (
            <button class="action-btn action-btn-danger" disabled={removing} onClick={() => void change(true)}>
              {removing ? 'Removing…' : 'Remove'}
            </button>
          )}
          {providerSetup && (
            <button class="action-btn" onClick={providerSetup.open}>{providerSetup.label}</button>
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
