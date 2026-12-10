import { CODING_AGENT_NAME } from '../../utils/formatChannel';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { CodingAgent } from '../../api/types';
import { repositories, appsList, enginePackaged, settingsScrollTarget } from '../../store/store';
import { resolveUser, resolveScope, resolveCodingAgent } from '../../store/composeSelections';
import { mentionableUsers } from '../../store/actions/users';
import { loadApps } from '../../store/actions/apps';
import { loadRepositories } from '../../store/actions/chat';
import { applyDestination, selectComposeCodingAgent, type ComposeMode } from '../../store/actions/compose';
import { openSettingsSubview } from '../../store/actions/menu';
import {
  destinationFromState,
  destinationToOptionValue,
  parseOptionValue,
  destinationCaption,
  LUCIDOS_SOURCE_REPO_NAME,
  REGISTER_REPO_OPTION_VALUE,
  type ComposeDestination,
} from '../../store/composeDestination';
import { useLingeringFlag } from '../../hooks/useDelayedLoading';
import { isReducedMotion, scaledDurationMs } from '../../utils/motion';
import { agentInstalling, codingAgentUpdates, refreshCodingAgentUpdates } from '../../store/codingAgentUpdates';
import { loadedOr } from '../../store/types';
import { buildDestinationOptions } from './composeDestinationOptions';
import { Dropdown } from '../shared/Dropdown';
import { CodingAgentPill } from '../shared/CodingAgentPill';
import { keepFocusOnPress } from '../../utils/dom';
import { focusPromptNow } from './promptFocus';

const PILLS_TRANSITION_MS = 200;
const PILLS_TRANSITION_SLACK_MS = 50;

function availableRowWidth(row: HTMLElement): number {
  const parent = row.parentElement;
  if (!parent) return row.clientWidth;
  const style = getComputedStyle(parent);
  return parent.clientWidth
    - (parseFloat(style.paddingLeft) || 0)
    - (parseFloat(style.paddingRight) || 0);
}

type DestinationSelectionDeps = {
  apply: typeof applyDestination;
  focusPrompt: () => void;
  openSettingsSubview: typeof openSettingsSubview;
  scrollToSetting: (anchor: string) => void;
};

type CodingAgentSelectionDeps = {
  selectAgent: typeof selectComposeCodingAgent;
  focusPrompt: () => void;
};

export function handleComposeDestinationSelection(
  threadId: string | null,
  value: string,
  deps: DestinationSelectionDeps = {
    apply: applyDestination,
    focusPrompt: focusPromptNow,
    openSettingsSubview,
    scrollToSetting: (anchor) => { settingsScrollTarget.value = anchor; },
  },
): void {
  if (value === REGISTER_REPO_OPTION_VALUE) {
    deps.openSettingsSubview('coding-agents');
    deps.scrollToSetting('coding-agents:repositories');
    return;
  }
  const destination = parseOptionValue(value);
  deps.apply(threadId, destination);
  deps.focusPrompt();
}

export function handleComposeCodingAgentSelection(
  threadId: string | null,
  value: string,
  deps: CodingAgentSelectionDeps = {
    selectAgent: selectComposeCodingAgent,
    focusPrompt: focusPromptNow,
  },
): void {
  void deps.selectAgent(threadId, value as CodingAgent);
  deps.focusPrompt();
}

type ListRetryDeps = { loadRepos: () => void; loadAppsList: () => void };

export function retryFailedDestinationLists(
  deps: ListRetryDeps = { loadRepos: loadRepositories, loadAppsList: loadApps },
): void {
  if (repositories.value.status === 'failed') deps.loadRepos();
  if (appsList.value.status === 'failed') deps.loadAppsList();
}

export function composeCodingAgentOptions(piUsable: boolean, copilotUsable = false) {
  return (Object.keys(CODING_AGENT_NAME) as CodingAgent[])
    .filter(value => (value !== 'pi' || piUsable) && (value !== 'copilot' || copilotUsable))
    .map(value => ({ value, label: CODING_AGENT_NAME[value] }));
}

export function ComposeDestinationRow({ threadId, toggleMode, fading }: {
  threadId: string | null;
  toggleMode: ComposeMode;
  fading: boolean;
}) {
  const reposLoadable = repositories.value;
  const appsLoadable = appsList.value;
  if (reposLoadable.status === 'not-loaded') void loadRepositories();
  if (appsLoadable.status === 'not-loaded') void loadApps();
  const listsPending = reposLoadable.status === 'loading' || reposLoadable.status === 'not-loaded'
    || appsLoadable.status === 'loading' || appsLoadable.status === 'not-loaded';
  const repos = reposLoadable.status === 'loaded' ? reposLoadable.data : [];
  const externalRepos = repos.filter(r => r.name !== LUCIDOS_SOURCE_REPO_NAME);
  const apps = appsLoadable.status === 'loaded' ? appsLoadable.data : [];

  const lastDestRef = useRef<ComposeDestination>({ kind: 'lucidos-agent' });
  const users = mentionableUsers.value;
  let dest = destinationFromState(toggleMode, resolveScope(threadId), resolveUser(threadId));
  if (fading) dest = lastDestRef.current;
  else lastDestRef.current = dest;

  const options = buildDestinationOptions({
    dest,
    apps,
    externalRepos,
    packaged: enginePackaged.value === true,
    listsPending,
    reposError: reposLoadable.status === 'failed' ? reposLoadable.error : null,
    appsError: appsLoadable.status === 'failed' ? appsLoadable.error : null,
    users,
  });

  const codingScope = dest.kind === 'coding' ? dest.scope : null;
  const scopeAppId = codingScope?.kind === 'app' ? codingScope.appId : null;
  const scopeRepoId = codingScope?.kind === 'external' ? codingScope.repoId : null;
  const appName = scopeAppId ? apps.find(a => a.id === scopeAppId)?.name : undefined;
  const repoName = scopeRepoId ? repos.find(r => r.id === scopeRepoId)?.name : undefined;
  const userName = dest.kind === 'user' ? users.find(p => p.id === dest.userId)?.name : undefined;

  const value = destinationToOptionValue(dest);
  const coding = dest.kind === 'coding';
  const installStatus = codingAgentUpdates.value;
  useEffect(() => {
    if (codingAgentUpdates.peek().status === 'not-loaded') void refreshCodingAgentUpdates();
  }, []);
  const known = installStatus.status === 'loaded' || installStatus.status === 'failed';
  const rows = loadedOr(installStatus, []);
  const usable = (id: CodingAgent) => rows.some((row) =>
    row.agent === id && row.state === 'installed' && !row.provider_missing && !agentInstalling(row),
  );
  const piUsable = usable('pi');
  const copilotUsable = usable('copilot');
  const agent = resolveCodingAgent(threadId);
  const showPiOption = piUsable || (agent === 'pi' && !known);
  const showCopilotOption = copilotUsable || (agent === 'copilot' && !known);
  const agentOptions = composeCodingAgentOptions(showPiOption, showCopilotOption);
  const piUnavailable = agent === 'pi' && known && !piUsable;
  const copilotUnavailable = agent === 'copilot' && known && !copilotUsable;

  const pillsMounted = useLingeringFlag(
    coding,
    isReducedMotion() ? 0 : scaledDurationMs(PILLS_TRANSITION_MS) + PILLS_TRANSITION_SLACK_MS,
  );
  const pillsLeaving = !coding && pillsMounted;
  const rowRef = useRef<HTMLDivElement>(null);
  const pillsRef = useRef<HTMLDivElement>(null);
  const prevPillsMountedRef = useRef(pillsMounted);
  const [pillsEntering, setPillsEntering] = useState(false);
  const [stacked, setStacked] = useState(false);
  const wrappedAtWidthRef = useRef(0);
  const wrappedPillsWidthRef = useRef(0);
  const pendingFocusRef = useRef<HTMLElement | null>(null);
  const justArrived = pillsMounted && !prevPillsMountedRef.current && !isReducedMotion();

  useLayoutEffect(() => {
    const wasMounted = prevPillsMountedRef.current;
    prevPillsMountedRef.current = pillsMounted;
    if (pillsMounted && !wasMounted && !isReducedMotion()) {
      setPillsEntering(true);
      void pillsRef.current?.offsetWidth;
      const frame = requestAnimationFrame(() => {
        setPillsEntering(false);
      });
      return () => cancelAnimationFrame(frame);
    }
    setPillsEntering(false);
  }, [pillsMounted]);

  useLayoutEffect(() => {
    wrappedAtWidthRef.current = 0;
    wrappedPillsWidthRef.current = 0;
  }, [options.length, agentOptions.length, value, piUnavailable, copilotUnavailable]);

  useLayoutEffect(() => {
    const target = pendingFocusRef.current;
    pendingFocusRef.current = null;
    if (target && document.activeElement !== target && rowRef.current?.contains(target)) {
      target.focus({ preventScroll: true });
    }
  }, [stacked]);

  useLayoutEffect(() => {
    if (!pillsMounted) {
      wrappedAtWidthRef.current = 0;
      wrappedPillsWidthRef.current = 0;
      if (stacked) setStacked(false);
      return;
    }
    const row = rowRef.current;
    const pills = pillsRef.current;
    const picker = row?.querySelector<HTMLElement>('.compose-destination-picker') ?? null;
    if (!row || !pills || !picker) return;

    const rememberFocus = () => {
      const active = document.activeElement;
      if (active instanceof HTMLElement && row.contains(active)) {
        pendingFocusRef.current = active;
      }
    };

    const measure = () => {
      if (pillsLeaving) return;
      const pillsBox = (pills.firstElementChild as HTMLElement | null) ?? pills;
      const pickerRect = picker.getBoundingClientRect();
      const pillsRect = pillsBox.getBoundingClientRect();
      if (pickerRect.height <= 0 || pillsRect.height <= 0) return;

      const avail = availableRowWidth(row);
      if (!stacked) {
        if (pillsRect.bottom <= pickerRect.top + 1) {
          wrappedAtWidthRef.current = avail;
          wrappedPillsWidthRef.current = pillsRect.width;
          rememberFocus();
          setStacked(true);
        } else {
          wrappedAtWidthRef.current = 0;
          wrappedPillsWidthRef.current = 0;
        }
        return;
      }

      const gap = parseFloat(getComputedStyle(row).columnGap) || 0;
      const pickerStretched = avail > 0 && pickerRect.width >= avail - 1;
      const fitsSideBySide = pickerRect.width > 0 && pillsRect.width > 0
        && pickerRect.width + gap + pillsRect.width <= avail - 1;
      const pillsShrank = wrappedPillsWidthRef.current > 0
        && pillsRect.width < wrappedPillsWidthRef.current - 0.5;
      if (fitsSideBySide || (pickerStretched && (avail > wrappedAtWidthRef.current || pillsShrank))) {
        rememberFocus();
        setStacked(false);
      }
    };

    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    if (row.parentElement) observer.observe(row.parentElement);
    observer.observe(row);
    observer.observe(picker);
    observer.observe(pills);
    return () => observer.disconnect();
  }, [pillsMounted, pillsLeaving, pillsEntering, stacked, value, options.length, agentOptions.length, piUnavailable, copilotUnavailable]);

  const pillsClass = `compose-coding-agent-pills${pillsLeaving ? ' leaving' : (pillsEntering || justArrived) ? ' entering' : ''}`;

  const pickerNode = (
    <Dropdown
      key="picker"
      options={options}
      value={value}
      placeholder="…"
      onChange={(v) => {
        handleComposeDestinationSelection(threadId, v);
      }}
      class="compose-destination-picker"
      onOpen={() => {
        retryFailedDestinationLists();
        if (coding) void refreshCodingAgentUpdates();
      }}
      restoreFocusOnSelect={false}
      markCurrent={false}
    />
  );

  const pillsNode = pillsMounted ? (
    <div
      key="pills"
      ref={pillsRef}
      class={pillsClass}
      role="group"
      aria-label="Coding agent"
      aria-hidden={pillsLeaving ? 'true' : undefined}
      inert={pillsLeaving}
    >
      <div class="segmented-control">
        {agentOptions.map((option) => (
          <CodingAgentPill
            key={option.value}
            agent={option.value}
            label={option.label}
            active={agent === option.value}
            onMouseDown={keepFocusOnPress}
            onClick={() => { handleComposeCodingAgentSelection(threadId, option.value); }}
          />
        ))}
        {piUnavailable && (
          <CodingAgentPill
            agent="pi"
            label="Pi unavailable"
            active
            disabled
          />
        )}
        {copilotUnavailable && (
          <CodingAgentPill
            agent="copilot"
            label="Copilot unavailable"
            active
            disabled
          />
        )}
      </div>
    </div>
  ) : null;

  return (
    <>
      <div class="compose-destination-caption">{destinationCaption(dest, { appName, repoName, userName })}</div>
      <div
        ref={rowRef}
        class="compose-destination-row"
        data-stacked={stacked ? 'true' : undefined}
      >
        {stacked ? pillsNode : pickerNode}
        {stacked ? pickerNode : pillsNode}
      </div>
    </>
  );
}
