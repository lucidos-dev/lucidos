import { AGENT_CATALOG, type AgentCatalogEntry } from '@lucidos/agent-catalog';
import { AgentBinaryPath } from './AgentBinaryPath';
import { PiBinaryRow } from './PiBinaryRow';
import { useCallback, useRef, useState } from 'preact/hooks';
import { getCodingAgentBinaries } from '../../api/client';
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
  const [refresh, setRefresh] = useState(0);
  const settles = useRef<Array<() => void>>([]);
  const { loadable: info, showLoading } = useLoadableFetch(getCodingAgentBinaries, [refresh], {
    keepLoadedWhileRefetching: true,
    onSettled: () => {
      const waiting = settles.current;
      settles.current = [];
      for (const settle of waiting) settle();
    },
  });
  const reload = useCallback(() => setRefresh((n) => n + 1), []);
  usePanelRefresh('coding agent binaries', () => new Promise<void>((resolve) => {
    settles.current.push(resolve);
    reload();
  }));

  function body() {
    if (info.status === 'failed') {
      return <LoadableError noun="coding agent binaries" error={info.error} />;
    }
    return (
      <LoadingFade
        showSkeleton={showLoading}
        skeleton={<ListSkeletonOf count={UNMANAGED_BINARY_AGENTS.length} containerClass="list-rows" row={(i) => <AgentRow agent={UNMANAGED_BINARY_AGENTS[i]!} />} />}
      >
        {info.status === 'loaded' && (
          <div class="list-rows">
            {UNMANAGED_BINARY_AGENTS.map((agent) => (
              <AgentRow
                key={agent.id}
                agent={agent}
                status={info.data[agent.statusKey as UnmanagedBinaryKey]}
                onChanged={reload}
              />
            ))}
            {MANAGED_BINARY_AGENTS.map((agent) => (
              <PiBinaryRow key={agent.id} agent={agent} refresh={refresh} />
            ))}
          </div>
        )}
      </LoadingFade>
    );
  }

  return (
    <div class="settings-section">
      <div class="settings-section-title" data-search-anchor="coding-agents:binaries">
        Binaries
        <Explainer title="Binaries">
          <p>
            Which binaries coding-agent threads run.
          </p>
          <p>
            Auto-detection covers the native installers, Homebrew, and PATH; set an
            explicit path only if detection picks the wrong binary or fails. Changes
            apply to new sessions.
          </p>
        </Explainer>
      </div>
      {body()}
    </div>
  );
}
