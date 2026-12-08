import { useEffect, useRef, useState } from 'preact/hooks';
import { skipCodingAgentUpdates } from '../../api/client/settings';
import { anchoredPanelStyle, useAnchoredPosition } from '../../hooks/useAnchoredPopover';
import {
  agentInstalling, agentIsUpdating, agentProgressView, clearRecentlyInstalled,
  codingAgentUpdatesAnchor, codingAgentUpdatesRunning, codingAgentUpdatesRevision,
  offerFrom, recentlyInstalledVersion, refreshCodingAgentUpdates, requestAgentUpdates,
  visibleCodingAgentUpdates,
} from '../../store/codingAgentUpdates';
import { configuredProviders, connectionStatus, mobileView } from '../../store/store';
import { errorDetail } from '../../utils/errorDetail';
import { CODING_AGENT_NAME } from '../../utils/formatChannel';
import { CheckIcon } from '../shared/icons';
import { Overlay } from '../shared/Overlay';
import { progressFillWidth } from '../shared/progressBar';
import { SurfaceHead } from '../shared/Surface';
import { CodingAgentIcon } from '../shared/ThreadTypeIcon';

const INSTALL_STATUS_POLL_MS = 2500;

export function CodingAgentUpdatesSlot() {
  const revision = codingAgentUpdatesRevision.value;
  const connected = connectionStatus.value;
  const providers = configuredProviders.value;
  useEffect(() => { void refreshCodingAgentUpdates(); }, [revision, connected, providers]);
  const running = codingAgentUpdatesRunning.value;
  useEffect(() => {
    if (!running) return;
    let stopped = false;
    async function poll() {
      await refreshCodingAgentUpdates();
      if (!stopped) timer = window.setTimeout(() => void poll(), INSTALL_STATUS_POLL_MS);
    }
    let timer = window.setTimeout(() => void poll(), INSTALL_STATUS_POLL_MS);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [running]);
  const anchor = codingAgentUpdatesAnchor.value;
  const rows = visibleCodingAgentUpdates.value;
  useEffect(() => {
    if (!running && !anchor) clearRecentlyInstalled();
  }, [running, anchor]);
  useEffect(() => {
    if (anchor && !rows.length) codingAgentUpdatesAnchor.value = null;
  }, [anchor, rows.length]);
  return anchor && rows.length ? <CodingAgentUpdatesPopover anchor={anchor} /> : null;
}

export function CodingAgentUpdatesPopover({ anchor }: { anchor: HTMLButtonElement }) {
  const panel = useRef<HTMLDivElement>(null);
  const position = useAnchoredPosition(anchor, panel, undefined, 'end');
  const rows = visibleCodingAgentUpdates.value;
  const view = mobileView.value;
  const running = codingAgentUpdatesRunning.value;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const targets = rows.flatMap(offerFrom);

  useEffect(() => {
    const dismissIfHidden = () => {
      if (!anchor.getClientRects().length) codingAgentUpdatesAnchor.value = null;
    };
    dismissIfHidden();
    window.addEventListener('resize', dismissIfHidden);
    return () => window.removeEventListener('resize', dismissIfHidden);
  }, [anchor, view]);
  useEffect(() => {
    if (position) panel.current?.focus({ preventScroll: true });
  }, [!!position]);

  async function act(update: boolean) {
    setBusy(true);
    setError(null);
    try {
      if (update) await requestAgentUpdates(targets);
      else {
        await skipCodingAgentUpdates(targets);
        await refreshCodingAgentUpdates();
      }
    } catch (failure) {
      setError(errorDetail(failure));
    } finally {
      setBusy(false);
    }
  }

  const disabled = busy || running || targets.length === 0;
  const anyUpdating = rows.some((row) =>
    (agentInstalling(row) && agentIsUpdating(row))
    || recentlyInstalledVersion(row.agent) !== null
    || row.update_pending,
  );
  const allDone = !running && targets.length === 0 && !error
    && rows.length > 0
    && rows.every((row) => recentlyInstalledVersion(row.agent) !== null && !row.last_error);
  const title = running ? (anyUpdating ? 'Updating' : 'Installing')
    : allDone ? 'Updated' : 'Updates';
  const showActions = !running && targets.length > 0;
  return (
    <Overlay open anchor={anchor} backdrop={false}
      onClose={() => {
        codingAgentUpdatesAnchor.value = null;
        if (!codingAgentUpdatesRunning.peek()) clearRecentlyInstalled();
      }}
      panelClass="surface coding-agent-updates-popover" panelRef={panel}
      panelRole="dialog" panelProps={{ 'aria-label': 'Updates', tabIndex: -1 }}
      panelStyle={{ ...anchoredPanelStyle(position), maxHeight: position?.maxHeight }}>
      <SurfaceHead title={title} actions={showActions ? <>
        <button class="action-btn action-btn-secondary" disabled={disabled} onClick={() => void act(false)}>Skip all</button>
        <button class="action-btn action-btn-confirm" disabled={disabled} onClick={() => void act(true)}>Update all</button>
      </> : undefined} />
      <div class="surface-body coding-agent-updates-list">
        {rows.map((row) => {
          const installing = agentInstalling(row);
          const view = installing ? agentProgressView(row) : null;
          const doneVersion = !installing ? recentlyInstalledVersion(row.agent) : null;
          return (
            <div class="coding-agent-update-row" key={row.agent}>
              <span class="coding-agent-update-icon"><CodingAgentIcon agent={row.agent} /></span>
              <span class="coding-agent-update-name">
                {CODING_AGENT_NAME[row.agent] ?? row.agent}
                {!installing && !doneVersion && row.update_pending && row.source !== 'managed' &&
                  <small>Switches to managed</small>}
              </span>
              <span class="coding-agent-update-version" role="status">
                {view
                  ? (view.percent !== null ? `${view.percent}%` : view.label)
                  : doneVersion
                    ? (
                      <span class="coding-agent-update-done">
                        <CheckIcon className="coding-agent-update-done-icon" />
                        <span>v{doneVersion}</span>
                      </span>
                    )
                    : `${row.installed_version} → ${row.latest_version}`}
              </span>
              {view && (
                <div class={`progress-bar coding-agent-update-progress${view.indeterminate ? ' managed-progress-bar-indeterminate' : ''}`}>
                  <div
                    key={view.indeterminate ? 'indeterminate' : 'determinate'}
                    class="progress-bar-fill"
                    style={view.indeterminate ? undefined : { width: progressFillWidth((view.percent ?? 0) / 100) }}
                  />
                </div>
              )}
              {doneVersion && (
                <div class="progress-bar coding-agent-update-progress coding-agent-update-progress-done" aria-hidden="true">
                  <div key="done" class="progress-bar-fill" />
                </div>
              )}
              {!installing && row.last_error && <div class="coding-agent-update-error error-text" role="alert">{row.last_error}</div>}
            </div>
          );
        })}
        {error && <div class="error-text coding-agent-update-error" role="alert">{error}</div>}
      </div>
      {anyUpdating && (
        <div class="surface-foot coding-agent-updates-note">
          Running sessions aren't interrupted. New sessions use the new version.
        </div>
      )}
    </Overlay>
  );
}
