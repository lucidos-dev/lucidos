import { usePiUsable } from './usePiUsable';
import { CODING_AGENT_NAME } from '../../utils/formatChannel';
import { useLayoutEffect, useRef, useState } from 'preact/hooks';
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
import { buildDestinationOptions } from './composeDestinationOptions';
import { Dropdown } from '../shared/Dropdown';
import { CodingAgentPill } from '../shared/CodingAgentPill';
import { keepFocusOnPress } from '../../utils/dom';
import { focusPromptNow } from './promptFocus';

const PILLS_TRANSITION_MS = 200;
const PILLS_TRANSITION_SLACK_MS = 50;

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

export function composeCodingAgentOptions(piUsable: boolean) {
  return (Object.keys(CODING_AGENT_NAME) as CodingAgent[])
    .filter(value => value !== 'pi' || piUsable)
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
  const { usable: piUsable, known: piKnown = true, recheck: recheckPi } = usePiUsable(true);
  const agent = resolveCodingAgent(threadId);
  const showPiOption = piUsable || (agent === 'pi' && !piKnown);
  const agentOptions = composeCodingAgentOptions(showPiOption);
  const piUnavailable = agent === 'pi' && piKnown && !piUsable;

  const pillsMounted = useLingeringFlag(
    coding,
    isReducedMotion() ? 0 : scaledDurationMs(PILLS_TRANSITION_MS) + PILLS_TRANSITION_SLACK_MS,
  );
  const pillsLeaving = !coding && pillsMounted;
  const pillsRef = useRef<HTMLDivElement>(null);
  const prevPillsMountedRef = useRef(pillsMounted);
  const [pillsEntering, setPillsEntering] = useState(false);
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

  const pillsClass = `compose-coding-agent-pills${pillsLeaving ? ' leaving' : (pillsEntering || justArrived) ? ' entering' : ''}`;

  return (
    <>
      <div class="compose-destination-caption">{destinationCaption(dest, { appName, repoName, userName })}</div>
      <div class="compose-destination-row">
        <Dropdown
          options={options}
          value={value}
          placeholder="…"
          onChange={(v) => {
            handleComposeDestinationSelection(threadId, v);
          }}
          class="compose-destination-picker"
          onOpen={() => {
            retryFailedDestinationLists();
            if (coding) recheckPi();
          }}
          restoreFocusOnSelect={false}
          markCurrent={false}
        />
        {pillsMounted && (
          <div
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
            </div>
          </div>
        )}
      </div>
    </>
  );
}
