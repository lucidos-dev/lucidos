import { useSignal, useSignalEffect, untracked } from '@preact/signals';
import { useEffect, useRef } from 'preact/hooks';
import {
  showToast, removeToast, codingAgentSessionVersion, configuredProviders, connectionStatus, engineRestarting, threadMap,
  effectiveThreadStatus, intelligenceLadderVersion, successorCardThreadId, successorCardPick,
} from '../../store/store';
import { getComposeSelectionOverride } from '../../store/composeSelections';
import { LADDER_PREFS } from '../../store/intelligenceLadderPrefs';
import { isActiveTurnStatus } from '../../store/threadModelSelections';
import { updateComposeSelection } from '../../store/actions/compose';
import { sendCodingAgentControl } from '../../store/actions/chat-claude-code';
import {
  fetchCodingAgentCommands, fetchSwitchEstimate, type CodingAgentCommandDef, type CodingAgentCommandOption,
  type CodingAgentCommandsResponse, type CodingAgentLadderRung, type CodingAgentModelValue,
  type CodingAgentReasoningEffort, type SuccessorImplementer,
} from '../../api/client';
import type { CodingAgent } from '../../api/types';
import { errorDetail } from '../../utils/errorDetail';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { failedIfFresh, loadedOr, type Loadable } from '../../store/types';
import { useModelSelection, type ModelSelectionPatch } from '../../hooks/useModelSelection';
import { copilotTierLabel, displayAgentEffort } from '../../store/copilotFusion';
import { decodePair, type ModelChoice, type TierChoice } from '../../store/modelSelection';
import { openIntelligenceLadder } from '../../store/actions/menu';
import { displayModelName } from '../../store/thread-events/exchange';
import { LADDER_LINK_ROW, LADDER_LINK_VALUE, rungListRows } from './rungRows';
import { rungSizerNames, shownRung, stepTargets, type ShownRung } from './rungControlParts';
import { CODING_AGENT_NAME } from './agentExitCopy';
import { askRungSwitch, checkHeldRung, checkRungVersion, expireUnloadedHeldRung, registerSendGate } from './rungSwitch';
import { continueInSuccessor } from '../../store/actions/successor';
import {
  CODING_AGENT_MODEL_LIST_TOAST_KEY, isOfflineStatus, reportCommandsLoadFailure, shouldDeferCommandsLoad,
} from './codingAgentCommandsErrors';
import { workspaceMap } from '../../store/workspaceState';
import { runTimeout } from '../../store/workspaceRun';

const MAX_RETRIES = 10;
const RETRY_DELAY_MS = 1000;

export function pickerRowValue(options: readonly CodingAgentCommandOption[], model: string): string {
  if (options.some(o => o.value === model)) return model;
  return options.find(o => o.value !== 'default' && o.resolved_model === model)?.value ?? model;
}

interface RungData {
  ladderVersion: number | null;
  providersVersion: string | null;
  commands: CodingAgentCommandDef[];
  currentModel: CodingAgentModelValue | null;
  currentEffort: CodingAgentReasoningEffort | null;
  pendingModel: CodingAgentModelValue | null;
  pendingEffort: CodingAgentReasoningEffort | null;
  defaultImplementer: CodingAgentCommandsResponse['default_implementer'];
  ladderRungs: CodingAgentLadderRung[];
}

interface CommandVersions {
  ladder: number;
  metadata: number;
  providers: string;
  session: number;
}

function providersVersionKey(providers: readonly string[] | null): string {
  return providers === null ? '__unloaded__' : [...providers].sort().join(',');
}

function commandVersions(agent: CodingAgent, threadId?: string): CommandVersions {
  return {
    ladder: LADDER_PREFS[agent].version.peek(),
    metadata: intelligenceLadderVersion.peek(),
    providers: providersVersionKey(configuredProviders.peek()),
    session: threadId ? codingAgentSessionVersion.peek() : 0,
  };
}

function sameVersions(a: CommandVersions, b: CommandVersions): boolean {
  return a.ladder === b.ladder && a.metadata === b.metadata && a.providers === b.providers && a.session === b.session;
}

const lastRead = workspaceMap<string, RungData>();
const inFlightPrefetch = workspaceMap<string, { versions: CommandVersions; request: Promise<CodingAgentCommandsResponse> }>();

function currentPrefetch(key: string, versions: CommandVersions) {
  const entry = inFlightPrefetch.get(key);
  return entry && sameVersions(entry.versions, versions) ? entry.request : undefined;
}

export function _resetRungCacheForTesting(): void {
  lastRead.clear();
  inFlightPrefetch.clear();
}

function toRungData(res: CodingAgentCommandsResponse, versions: CommandVersions): RungData {
  return {
    ladderVersion: versions.ladder,
    providersVersion: versions.providers,
    commands: res.control_commands,
    currentModel: (res.current_model as CodingAgentModelValue) ?? null,
    currentEffort: (res.current_reasoning_effort as CodingAgentReasoningEffort) ?? null,
    pendingModel: (res.pending_model as CodingAgentModelValue) ?? null,
    pendingEffort: (res.pending_reasoning_effort as CodingAgentReasoningEffort) ?? null,
    defaultImplementer: res.default_implementer ?? null,
    ladderRungs: res.ladder_rungs ?? [],
  };
}

function warmComposeAgents(activeAgent: CodingAgent): void {
  if (shouldDeferCommandsLoad()) return;
  for (const candidate of Object.keys(CODING_AGENT_NAME) as CodingAgent[]) {
    if (candidate === activeAgent) continue;
    const key = `compose:${candidate}`;
    const versions = commandVersions(candidate);
    const cached = lastRead.get(key);
    if ((cached && cached.providersVersion === versions.providers) || currentPrefetch(key, versions)) continue;
    const request = fetchCodingAgentCommands(undefined, '', candidate);
    const entry = { versions, request };
    inFlightPrefetch.set(key, entry);
    request
      .then((res) => {
        if (sameVersions(versions, commandVersions(candidate)) && res && Array.isArray(res.control_commands)) {
          lastRead.set(key, toRungData(res, versions));
        }
      })
      .catch((err: unknown) => {
        // BEST-EFFORT: compose prefetch only warms the cache for other agents; switching to that agent runs loadNow(), which retries and toasts on failure.
        console.warn(`[rung] prefetch for ${candidate} failed:`, err);
      })
      .finally(() => {
        if (inFlightPrefetch.get(key) === entry) inFlightPrefetch.delete(key);
      });
  }
}

function forProviders(loadable: Loadable<RungData>, providers: string): Loadable<RungData> {
  return loadable.status === 'loaded' && loadable.data.providersVersion !== providers
    ? { status: 'not-loaded' }
    : loadable;
}

function cachedRead(requestKey: string): Loadable<RungData> {
  const data = lastRead.get(requestKey);
  return forProviders(data ? { status: 'loaded', data } : { status: 'not-loaded' }, providersVersionKey(configuredProviders.peek()));
}

const NO_DATA: RungData = {
  ladderVersion: null,
  providersVersion: null,
  commands: [],
  currentModel: null,
  currentEffort: null,
  pendingModel: null,
  pendingEffort: null,
  defaultImplementer: null,
  ladderRungs: [],
};

export interface RungStateProps {
  threadId?: string;
  composeThreadId?: string;
  codingAgent: CodingAgent;
}

export function useRungState({ threadId, composeThreadId, codingAgent: agent }: RungStateProps) {
  const loadSeqRef = useRef(0);
  const retryTimerRef = useRef<number | null>(null);
  const retryCountRef = useRef(0);
  const revision = LADDER_PREFS[agent].version;
  const requestVersion = revision.value;
  const metadataVersion = intelligenceLadderVersion.value;
  const providersVersion = providersVersionKey(configuredProviders.value);
  const inCompose = !threadId;
  const requestKey = threadId ?? `compose:${agent}`;
  const read = useSignal<{ key: string; loadable: Loadable<RungData>; fresh: boolean }>({
    key: requestKey,
    loadable: cachedRead(requestKey),
    fresh: false,
  });
  const sending = useSignal(false);
  const heldRead = () => forProviders(
    read.value.key === requestKey ? read.value.loadable : cachedRead(requestKey),
    providersVersionKey(configuredProviders.peek()),
  );
  const currentRead = heldRead();
  const { ladderVersion, commands, currentModel, currentEffort, pendingModel, pendingEffort, defaultImplementer, ladderRungs } =
    loadedOr(currentRead, NO_DATA);
  const ladderIsCurrent = ladderVersion === requestVersion;
  const freshForKey = read.value.key === requestKey && read.value.fresh && ladderIsCurrent;

  const optionsOf = (subtype: string) =>
    commands.find(c => c.subtype === subtype)?.params[0]?.options ?? [];
  const modelOptions = optionsOf('set_model');
  const tierVocabulary: TierChoice[] = optionsOf('set_reasoning_effort');

  const draftOverride = inCompose ? getComposeSelectionOverride(composeThreadId) : null;
  const rawDraftModel = draftOverride?.ccModel ?? null;
  const rawDraftEffort = draftOverride?.ccReasoningEffort ?? null;
  const loadedForKey = currentRead.status === 'loaded';
  const draftModelMatchesAgent = !rawDraftModel
    || !freshForKey
    || (modelOptions.length === 0 && ladderRungs.length === 0)
    || modelOptions.some(o => o.value === rawDraftModel || o.resolved_model === rawDraftModel)
    || ladderRungs.some(r => r.model === rawDraftModel);
  const resolvedDraftModel = draftModelMatchesAgent
    ? (rawDraftModel ?? currentModel ?? defaultImplementer?.model ?? null)
    : null;
  const matchedModelOption = resolvedDraftModel
    ? modelOptions.find(o => o.value === resolvedDraftModel || o.resolved_model === resolvedDraftModel)
    : undefined;
  const allowedEfforts = matchedModelOption?.reasoning_efforts && matchedModelOption.reasoning_efforts.length > 0
    ? matchedModelOption.reasoning_efforts
    : tierVocabulary.map(t => t.value);
  const draftEffortMatchesAgent = draftModelMatchesAgent && (
    !rawDraftEffort
    || !freshForKey
    || allowedEfforts.length === 0
    || allowedEfforts.includes(rawDraftEffort)
  );
  const heldCardPick = () => threadId && successorCardThreadId.value === threadId
    && successorCardPick.value?.threadId === threadId ? successorCardPick.value : null;
  const held = heldCardPick();
  const cardPick = held?.agent === agent && held.ladderVersion === requestVersion ? held : null;
  const effectiveModel = ((draftModelMatchesAgent ? rawDraftModel : null) ?? cardPick?.model ?? currentModel) as CodingAgentModelValue | null;
  const effectiveEffort = ((draftEffortMatchesAgent ? rawDraftEffort : null) ?? (cardPick ? cardPick.effort : currentEffort)) as CodingAgentReasoningEffort | null;
  const thread = threadId ? threadMap.value.get(threadId) : undefined;
  const running = !inCompose && !!thread && isActiveTurnStatus(effectiveThreadStatus(thread));
  const hasPending = running && (pendingModel !== null || pendingEffort !== null);

  useEffect(() => {
    if (!inCompose || !freshForKey) return;
    const clearModel = rawDraftModel !== null && !draftModelMatchesAgent;
    const clearEffort = rawDraftEffort !== null && !draftEffortMatchesAgent;
    if (!clearModel && !clearEffort) return;
    const current = getComposeSelectionOverride(composeThreadId);
    const patch: { ccModel?: null; ccReasoningEffort?: null } = {};
    if (clearModel && current.ccModel === rawDraftModel) patch.ccModel = null;
    if (clearEffort && current.ccReasoningEffort === rawDraftEffort) patch.ccReasoningEffort = null;
    if (Object.keys(patch).length > 0) updateComposeSelection(composeThreadId ?? null, patch);
  }, [inCompose, freshForKey, rawDraftModel, rawDraftEffort, draftModelMatchesAgent, draftEffortMatchesAgent, composeThreadId]);

  const modelChoices: ModelChoice[] = modelOptions.map(o => ({
    value: o.value,
    label: o.label,
    description: o.description,
    reasoningEfforts: o.reasoning_efforts ?? [],
    tierLabel: agent === 'copilot'
      ? (effort, fallback) => copilotTierLabel(agent, o.value, effort, fallback)
      : undefined,
  }));
  const selection = useModelSelection({
    models: modelChoices,
    vocabulary: tierVocabulary,
    model: effectiveModel ? pickerRowValue(modelOptions, effectiveModel) : 'default',
    effort: effectiveEffort,
    labelFor: displayModelName,
    onChange: applySelectionOverride,
  });

  function applySelectionOverride(patch: ModelSelectionPatch) {
    if (!inCompose) return;
    const model = patch.model === 'default' ? null : patch.model as CodingAgentModelValue;
    const effort = patch.reasoningEffort as CodingAgentReasoningEffort | null;
    updateComposeSelection(composeThreadId ?? null, { ccModel: model, ccReasoningEffort: effort });
  }

  function clearRetryTimer() {
    if (retryTimerRef.current !== null) {
      clearTimeout(retryTimerRef.current);
      retryTimerRef.current = null;
    }
  }

  function setLoaded(key: string, data: RungData) {
    lastRead.set(key, data);
    read.value = { key, loadable: { status: 'loaded', data }, fresh: true };
  }

  function load() {
    untracked(loadNow);
  }

  function loadNow() {
    clearRetryTimer();
    const seq = ++loadSeqRef.current;
    if (shouldDeferCommandsLoad()) return;
    const repoId = threadId ? undefined : '';
    const requestAgent = threadId ? undefined : agent;
    const current = heldRead();
    if (current.status === 'not-loaded') {
      read.value = { key: requestKey, loadable: { status: 'loading' }, fresh: false };
    }
    const versions = commandVersions(agent, threadId);
    const req = (!threadId ? currentPrefetch(requestKey, versions) : undefined)
      ?? fetchCodingAgentCommands(threadId, repoId, requestAgent);
    const superseded = () => seq !== loadSeqRef.current || !sameVersions(versions, commandVersions(agent, threadId));
    req
      .then((res) => {
        if (superseded()) return;
        setLoaded(requestKey, toRungData(res, versions));
        removeToast(CODING_AGENT_MODEL_LIST_TOAST_KEY);
        retryCountRef.current = 0;
      })
      .catch((err: unknown) => {
        if (superseded() || shouldDeferCommandsLoad()) return;
        if (retryCountRef.current < MAX_RETRIES) {
          retryCountRef.current++;
          retryTimerRef.current = runTimeout(load, RETRY_DELAY_MS);
        } else {
          read.value = { key: requestKey, loadable: failedIfFresh(heldRead(), err), fresh: false };
          reportCommandsLoadFailure(
            CODING_AGENT_MODEL_LIST_TOAST_KEY,
            'Failed to load the model list',
            'RungState',
            err,
          );
        }
      });
  }

  useEffect(() => {
    retryCountRef.current = 0;
    if (read.peek().key !== requestKey) {
      read.value = { key: requestKey, loadable: cachedRead(requestKey), fresh: false };
    }
    load();
    let active = true;
    if (inCompose) {
      prefetchWhenIdle({ preload: async () => {
        if (active) warmComposeAgents(agent);
      } });
    }
    return () => {
      active = false;
      clearRetryTimer();
    };
  }, [requestKey, agent, inCompose, requestVersion, metadataVersion, providersVersion]);

  useEffect(() => () => {
    loadSeqRef.current++;
    removeToast(CODING_AGENT_MODEL_LIST_TOAST_KEY);
  }, []);

  useSignalEffect(() => {
    if (codingAgentSessionVersion.value > 0) {
      retryCountRef.current = 0;
      load();
    }
  });

  const wasRestartingRef = useRef(false);
  useSignalEffect(() => {
    const restarting = engineRestarting.value;
    const transitionedToReady = wasRestartingRef.current && !restarting;
    wasRestartingRef.current = restarting;
    if (transitionedToReady) {
      retryCountRef.current = 0;
      load();
    }
  });

  const wasOfflineRef = useRef(isOfflineStatus(connectionStatus.peek()));
  useSignalEffect(() => {
    const status = connectionStatus.value;
    const offline = isOfflineStatus(status);
    const reconnected = wasOfflineRef.current && status === 'connected';
    wasOfflineRef.current = offline;
    if (offline) {
      clearRetryTimer();
    } else if (reconnected) {
      retryCountRef.current = 0;
      load();
    }
  });

  const defaultPair = defaultImplementer
    ? { model: defaultImplementer.model, effort: effectiveEffort ?? defaultImplementer.effort }
    : null;

  const effortLabel = (model: string, effort: string) => displayAgentEffort(agent, model, effort);

  const rungList = ladderIsCurrent
    ? rungListRows({
      rungs: ladderRungs,
      options: modelOptions,
      model: hasPending ? (pendingModel ?? effectiveModel) : effectiveModel,
      effort: hasPending ? pendingEffort : selection.effort,
      modelLabel: displayModelName,
      effortLabel,
      defaultPair,
    })
    : { rows: [LADDER_LINK_ROW], current: '' };

  const shown: ShownRung | null = shownRung({
    loaded: loadedForKey,
    rungs: ladderRungs,
    options: modelOptions,
    model: effectiveModel,
    effort: effectiveEffort,
    defaultPair,
    agentName: CODING_AGENT_NAME[agent],
    modelLabel: displayModelName,
    effortLabel,
  });
  if (shown && hasPending) {
    const nextModel = pendingModel ?? effectiveModel;
    if (nextModel) {
      const nextLabel = ladderRungs.find(r => r.model === nextModel)?.label
        ?? modelOptions.find(o => o.value === nextModel || o.resolved_model === nextModel)?.label
        ?? displayModelName(nextModel);
      shown.nextTurn = [nextLabel, pendingEffort ? effortLabel(nextModel, pendingEffort) : null].filter(Boolean).join(' · ');
    }
  }

  function patchData(patch: Partial<RungData>) {
    const loadedData = read.value.key === requestKey ? read.value.loadable : cachedRead(requestKey);
    if (loadedData.status === 'loaded') setLoaded(requestKey, { ...loadedData.data, ...patch });
  }

  function runModelOf(model: string): string {
    return modelOptions.find(o => o.value === model)?.resolved_model ?? model;
  }

  const directPickIsCurrent = () => checkRungVersion(agent, ladderVersion);

  async function switchProceeds(
    startedThreadId: string,
    pair: { model: string; effort: string | null },
    label: string,
    checkPick = directPickIsCurrent,
    alwaysAsk = false,
  ): Promise<boolean> {
    let estimate;
    try {
      estimate = await fetchSwitchEstimate(startedThreadId, runModelOf(pair.model), pair.effort);
    } catch {
      if (!checkPick()) return false;
      if (!alwaysAsk) return true;
      estimate = { context_tokens: null, rebuilds_cache: 'unknown' as const, extra_cost_usd: null };
    }
    if (!checkPick()) return false;
    if (estimate.rebuilds_cache === 'no' && !alwaysAsk) return true;
    const implementer: SuccessorImplementer = { coding_agent_model: pair.model, reasoning_effort: pair.effort };
    const startedThread = threadMap.value.get(startedThreadId);
    const choice = await askRungSwitch({
      from: rungList.rows.find(r => r.value === rungList.current)?.label ?? 'this rung',
      to: label,
      extraCostUsd: estimate.extra_cost_usd,
      rebuild: estimate.rebuilds_cache,
      canHandOff: startedThread !== undefined && effectiveThreadStatus(startedThread) === 'idle',
    });
    if (choice === 'handoff') {
      if (!checkPick()) return false;
      try {
        await continueInSuccessor(startedThreadId, implementer);
      } catch (err) {
        showToast(`Could not continue in a fresh session on ${label}: ${errorDetail(err)}`, 'error');
      }
    }
    return choice === 'switch';
  }

  async function recordPick(
    startedThreadId: string,
    pair: { model: string; effort: string | null },
    checkPick = directPickIsCurrent,
  ): Promise<boolean> {
    if (!checkPick()) return false;
    const cmd = commands.find(c => c.subtype === 'set_model');
    if (!cmd) return false;
    const effort = pair.effort as CodingAgentReasoningEffort | null;
    const request = { subtype: cmd.subtype, [cmd.params[0].key]: pair.model, ...(effort ? { effort } : {}) };
    if (!await sendCodingAgentControl(startedThreadId, request)) return false;
    const liveThread = threadMap.value.get(startedThreadId);
    const liveRunning = !inCompose && !!liveThread && isActiveTurnStatus(effectiveThreadStatus(liveThread));
    if (liveRunning) {
      const sameModel = pair.model === currentModel || runModelOf(pair.model) === currentModel;
      const sameEffort = (effort ?? null) === (currentEffort ?? null);
      if (sameModel && sameEffort) {
        patchData({ pendingModel: null, pendingEffort: null });
      } else {
        patchData({ pendingModel: pair.model as CodingAgentModelValue, pendingEffort: effort });
      }
    } else {
      patchData({
        currentModel: pair.model as CodingAgentModelValue,
        currentEffort: effort,
        pendingModel: null,
        pendingEffort: null,
      });
    }
    return true;
  }

  function cardPickRidesSend(sendThreadId: string): boolean {
    return sendThreadId === threadId && heldCardPick() !== null;
  }

  async function cardPickSendProceeds(sendThreadId: string): Promise<boolean> {
    const held = heldCardPick();
    if (!held) return true;
    const checkPick = () => checkHeldRung(held);
    if (!checkPick()) return false;
    if (!commands.some(c => c.subtype === 'set_model')) return expireUnloadedHeldRung(held);
    const pair = { model: held.model, effort: held.effort };
    const label = [
      displayModelName(pair.model),
      pair.effort ? effortLabel(pair.model, pair.effort) : null,
    ].filter(Boolean).join(' · ');
    if (!await switchProceeds(sendThreadId, pair, label, checkPick, true)) return false;
    if (!await recordPick(sendThreadId, pair, checkPick)) return false;
    if (successorCardPick.peek() === held) successorCardPick.value = null;
    return true;
  }
  const sendGateRef = useRef({ asks: cardPickRidesSend, proceeds: cardPickSendProceeds });
  sendGateRef.current = { asks: cardPickRidesSend, proceeds: cardPickSendProceeds };
  useEffect(() => registerSendGate({
    asks: (id) => sendGateRef.current.asks(id),
    proceeds: (id) => sendGateRef.current.proceeds(id),
  }), []);

  async function pickModelSelection(encoded: string, label: string, quiet = false) {
    if (ladderVersion !== revision.peek()) return;
    const cmd = commands.find(c => c.subtype === 'set_model');
    if (!cmd) return;
    const pair = decodePair(encoded);
    if (!threadId) {
      selection.pick(encoded);
      if (!quiet) showToast(`${cmd.label}: ${label}`, 'success');
      return;
    }
    if (successorCardThreadId.value === threadId) {
      successorCardPick.value = { threadId, agent, model: pair.model, effort: pair.effort, ladderVersion };
      return;
    }
    sending.value = true;
    try {
      if (!await switchProceeds(threadId, pair, label)) return;
      if (!await recordPick(threadId, pair)) return;
      if (!quiet) showToast(`${running ? 'Next turn' : cmd.label}: ${label}`, 'success');
    } finally {
      sending.value = false;
    }
  }

  function pickRung(value: string) {
    if (value === LADDER_LINK_VALUE) {
      openIntelligenceLadder(agent);
      return;
    }
    const label = rungList.rows.find(r => r.value === value)?.label ?? value;
    void pickModelSelection(value, label);
  }

  const steps = stepTargets(rungList.rows, rungList.current);

  function step(direction: -1 | 1) {
    const target = direction === -1 ? steps.prev : steps.next;
    if (target === null || sending.value) return;
    const label = rungList.rows.find(r => r.value === target)?.label ?? target;
    void pickModelSelection(target, label, true);
  }

  const sizerNames = shown ? rungSizerNames(ladderRungs, shown.name) : [];
  const failed = currentRead.status === 'failed';
  const lastComposeFaceRef = useRef<{ shown: ShownRung; sizerNames: string[] } | null>(null);
  if (!inCompose) {
    lastComposeFaceRef.current = null;
  } else if (shown) {
    lastComposeFaceRef.current = { shown, sizerNames };
  } else if (failed) {
    lastComposeFaceRef.current = null;
  }
  const displayShown = shown ?? (inCompose ? lastComposeFaceRef.current?.shown ?? null : null);
  const displaySizerNames = shown ? sizerNames : (inCompose ? lastComposeFaceRef.current?.sizerNames ?? [] : []);

  return { sending, shown: displayShown, failed, sizerNames: displaySizerNames, rungList, pickRung, steps, step };
}
