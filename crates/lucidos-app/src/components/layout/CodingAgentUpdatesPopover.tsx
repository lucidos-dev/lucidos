import { useEffect, useRef, useState } from 'preact/hooks';
import { skipCodingAgentUpdates } from '../../api/client/settings';
import { anchoredPanelStyle, useAnchoredPosition } from '../../hooks/useAnchoredPopover';
import {
  agentInstalling, agentIsUpdating, agentProgressView, clearRecentlyInstalled,
  codingAgentProviderReadinessTimedOut, codingAgentUpdatesAnchor, codingAgentUpdatesRunning, codingAgentUpdatesRevision,
  offerFrom, recentlyInstalledVersion, refreshCodingAgentUpdates, requestAgentUpdates,
  visibleCodingAgentUpdates,
} from '../../store/codingAgentUpdates';
import { openSettingsSubview } from '../../store/actions/menu';
import { configuredProviders, connectionStatus, mobileView } from '../../store/store';
import { errorDetail } from '../../utils/errorDetail';
import { CODING_AGENT_NAME } from '../../utils/formatChannel';
import { CheckIcon, CloseIcon, DownloadIcon } from '../shared/icons';
import { Overlay } from '../shared/Overlay';
import { progressFillWidth } from '../shared/progressBar';
import { SurfaceHead } from '../shared/Surface';
import { CodingAgentIcon } from '../shared/ThreadTypeIcon';
import type { CodingAgentVersion } from '../../api/client/settings';
import { runTimeout } from '../../store/workspaceRun';

const INSTALL_STATUS_POLL_MS = 2500;
const MAX_PROVIDER_READINESS_RETRIES = 20;

export function CodingAgentUpdatesSlot() {
  const revision = codingAgentUpdatesRevision.value;
  const connected = connectionStatus.value;
  const providersKey = configuredProviders.value?.join(',') ?? null;
  useEffect(() => {
    if (connected !== 'connected') return;
    void refreshCodingAgentUpdates();
  }, [revision, connected, providersKey]);
  const running = codingAgentUpdatesRunning.value;
  const hasProviderReadinessTimeout = codingAgentProviderReadinessTimedOut.value;
  useEffect(() => {
    if (connected !== 'connected' || running || !hasProviderReadinessTimeout) return;
    let stopped = false;
    let attempts = 0;
    async function poll() {
      attempts += 1;
      await refreshCodingAgentUpdates();
      if (!stopped && attempts < MAX_PROVIDER_READINESS_RETRIES) {
        timer = runTimeout(() => void poll(), INSTALL_STATUS_POLL_MS);
      }
    }
    let timer = runTimeout(() => void poll(), INSTALL_STATUS_POLL_MS);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [connected, providersKey, running, hasProviderReadinessTimeout]);
  useEffect(() => {
    if (!running) return;
    let stopped = false;
    async function poll() {
      await refreshCodingAgentUpdates();
      if (!stopped) timer = runTimeout(() => void poll(), INSTALL_STATUS_POLL_MS);
    }
    let timer = runTimeout(() => void poll(), INSTALL_STATUS_POLL_MS);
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
  const restoreFocus = useRef(false);
  const position = useAnchoredPosition(anchor, panel, undefined, 'end');
  const rows = visibleCodingAgentUpdates.value;
  const view = mobileView.value;
  const running = codingAgentUpdatesRunning.value;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const targets = rows.flatMap(offerFrom);
  const skipTargets = rows.filter((row) => !row.rollback).flatMap(offerFrom);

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

  function closePopover() {
    codingAgentUpdatesAnchor.value = null;
    if (!codingAgentUpdatesRunning.peek()) clearRecentlyInstalled();
  }

  function openCodingAgentSettings() {
    closePopover();
    openSettingsSubview('coding-agents');
  }

  async function act(update: boolean, selection: CodingAgentVersion[]) {
    if (selection.length === 0) return;
    if (panel.current?.contains(document.activeElement)) restoreFocus.current = true;
    setBusy(true);
    setError(null);
    try {
      if (update) await requestAgentUpdates(selection);
      else {
        await skipCodingAgentUpdates(selection);
        await refreshCodingAgentUpdates();
      }
    } catch (failure) {
      setError(errorDetail(failure));
    } finally {
      setBusy(false);
    }
  }

  const disabled = busy || running || targets.length === 0;
  const plural = targets.length > 1;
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
  useEffect(() => {
    if (!restoreFocus.current || !panel.current) return;
    if (panel.current.contains(document.activeElement)) {
      if (!busy) restoreFocus.current = false;
      return;
    }
    restoreFocus.current = false;
    panel.current.focus({ preventScroll: true });
  }, [rows, showActions, busy]);
  return (
    <Overlay open anchor={anchor} backdrop={false}
      onClose={closePopover}
      panelClass="surface coding-agent-updates-popover" panelRef={panel}
      panelRole="dialog" panelProps={{ 'aria-label': 'Updates', tabIndex: -1 }}
      panelStyle={{ ...anchoredPanelStyle(position), maxHeight: position?.maxHeight }}>
      <SurfaceHead title={title} actions={showActions ? <>
        {skipTargets.length > 0 && (
          <button type="button" class="action-btn action-btn-secondary" disabled={disabled} onClick={() => void act(false, skipTargets)}>
            {skipTargets.length > 1 ? 'Skip all' : 'Skip'}
          </button>
        )}
        <button type="button" class="action-btn action-btn-confirm" disabled={disabled} onClick={() => void act(true, targets)}>
          {plural ? 'Update all' : 'Update'}
        </button>
      </> : undefined} />
      <div class="surface-body coding-agent-updates-list">
        {rows.map((row) => {
          const installing = agentInstalling(row);
          const view = installing ? agentProgressView(row) : null;
          const doneVersion = !installing ? recentlyInstalledVersion(row.agent) : null;
          const rowOffer = offerFrom(row);
          const showRowActions = showActions && plural && !installing && !doneVersion && rowOffer.length > 0;
          const name = CODING_AGENT_NAME[row.agent] ?? row.agent;
          const versionText = `${row.installed_version} → ${row.latest_version}`;
          return (
            <div class={`coding-agent-update-row${showRowActions ? ' coding-agent-update-row-multi' : ''}`} key={row.agent}>
              <span class="coding-agent-update-icon"><CodingAgentIcon agent={row.agent} /></span>
              {showRowActions ? (
                <>
                  <span class="coding-agent-update-meta">
                    <span class="coding-agent-update-name">
                      {name}
                      {row.update_pending && row.source !== 'managed' &&
                        <small>Switches to managed</small>}
                    </span>
                    <span class="coding-agent-update-version" role="status">{versionText}</span>
                  </span>
                  <span class="coding-agent-update-row-actions">
                    {!row.rollback && (
                      <button
                        type="button"
                        class="icon-btn row-icon"
                        disabled={disabled}
                        aria-label={`Skip ${name}`}
                        data-tooltip={`Skip ${name}`}
                        onClick={() => void act(false, rowOffer)}
                      >
                        <CloseIcon />
                      </button>
                    )}
                    <button
                      type="button"
                      class="icon-btn row-icon coding-agent-update-row-update"
                      disabled={disabled}
                      aria-label={`Update ${name}`}
                      data-tooltip={`Update ${name}`}
                      onClick={() => void act(true, rowOffer)}
                    >
                      <DownloadIcon />
                    </button>
                  </span>
                </>
              ) : (
                <>
                  <span class="coding-agent-update-name">
                    {name}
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
                        : versionText}
                  </span>
                </>
              )}
              {view && (
                <div class={`progress-bar coding-agent-update-progress${view.indeterminate ? ' progress-bar-indeterminate' : ''}`}>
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
      <div class="surface-foot coding-agent-updates-note">
        {anyUpdating && (
          <span>Running sessions aren't interrupted. New sessions use the new version.</span>
        )}
        <button type="button" class="accent-link coding-agent-updates-settings-link" onClick={openCodingAgentSettings}>
          Coding agent settings
        </button>
      </div>
    </Overlay>
  );
}
