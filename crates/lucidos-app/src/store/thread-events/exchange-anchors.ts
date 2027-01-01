import type { SavedScroll } from '../savedScroll';
import type { ThreadStatus } from '../../generated/thread-lifecycle';
import { UNANCHORABLE_ASYNC_EVENTS, computeExchanges, dividerStillAwaitsUser, isUnsentExchange } from './exchange-grouping';
import { isChangeLifecycleEvent, type Exchange } from './exchange';
import type { ThreadState } from './thread-meta';
import { isTurnlessBoundary, type CodingAgentExit, type StoredEvent } from './thread-event-types';
import type { OngoingGroup } from '../store';
import type { ProviderError } from '../../generated/thread-event-wire';

export interface ExchangeError {
  message: string;
  agentExit?: CodingAgentExit;
  providerError?: ProviderError;
  spendCap?: { provider: string; resets_at: string | null; message: string };
  eventId?: string;
}

export function exchangeError(exchange: Exchange): ExchangeError | null {
  for (const { event } of exchange.steps) {
    if (event.type === 'ResponseFailed' || event.type === 'SupersededRunFailed') return { message: event.error, agentExit: event.agent_exit, providerError: event.provider_error, spendCap: event.spend_cap, eventId: event._eventId };
  }
  return null;
}

export function stampedEventIds(exchange: Exchange): string[] {
  const ids: string[] = [];
  const starter = exchangeStarterId(exchange);
  if (starter) ids.push(starter);
  const failure = exchangeError(exchange)?.eventId;
  if (failure) ids.push(failure);
  for (const { event } of exchange.steps) {
    if (event.type === 'WidgetShown' && event._eventId) ids.push(event._eventId);
  }
  return ids;
}

export function exchangeStarterId(exchange: Exchange): string | undefined {
  if (exchange.continuationFragment) return undefined;
  return exchange.userEvent._eventId;
}

export type LandingGroup = Extract<OngoingGroup, 'blocked' | 'review'>;

export type LandingTarget =
  | { kind: 'card'; eventId: string }
  | { kind: 'card-not-loaded'; newestTurnId: string | null }
  | { kind: 'unread-turn'; eventId: string; lastEventId: string }
  | { kind: 'turn'; eventId: string | null };

export interface UnreadReadRequests {
  firstTurnId: string | null;
  lastTurnId: string | null;
  clearedBeforeFirst: boolean;
}

export interface UnreadReadRequestOptions {
  readerDeviceIds?: readonly string[] | null;
  integrated?: boolean;
}

function clearsReadRequest(
  event: StoredEvent,
  readerDeviceIds?: readonly string[] | null,
  integrated = false,
): boolean {
  switch (event.type) {
    case 'ThreadReplySeen':
      if (!event.personal) return true;
      return event.actor?.kind === 'device'
        && !!readerDeviceIds?.includes(event.actor.device_id);
    case 'ThreadReadNotRequested':
      return event.supersedes_request === true;
    case 'ThreadArchived':
      return true;
    case 'MessageReceived':
      return event.mode !== 'agent' && event.mode !== 'engine';
    case 'CodingAgentUserMessageSent':
      return true;
    case 'PromptInjected':
      return event.mode === 'human';
    case 'UserQuestionAnswered':
      return event.actor?.kind === 'device'
        || (event.actor?.kind === 'api' && event.actor.mode === 'human');
    case 'ChangeProposed':
      return !!event.change_id && !event.set_aside;
    case 'ProposalWithheld':
      return !integrated && !event.agent_returns && event.reason === 'hardening_missing';
    default:
      return false;
  }
}

function exchangeStarterAtOrBefore(exchanges: readonly Exchange[], seq: number): string | null {
  for (let i = exchanges.length - 1; i >= 0; i--) {
    const ex = exchanges[i];
    if (ex.userSeq > seq) continue;
    if (isTurnlessBoundary(ex.userEvent) || isUnsentExchange(ex)) continue;
    const starter = exchangeStarterId(ex);
    if (starter) return starter;
  }
  return null;
}

export function unreadReadRequestTurns(
  events: ReadonlyMap<number, StoredEvent>,
  exchanges: readonly Exchange[],
  options?: UnreadReadRequestOptions,
): UnreadReadRequests {
  const readerDeviceIds = options?.readerDeviceIds;
  const integrated = options?.integrated ?? false;
  const ordered = Array.from(events.entries()).sort((a, b) => a[0] - b[0]);
  let unreadSeqs: number[] = [];
  let clearedBeforeFirst = false;
  for (const [seq, event] of ordered) {
    if (event.type === 'ThreadReadRequested') {
      if (integrated && event.parent_report) continue;
      unreadSeqs.push(seq);
    } else if (clearsReadRequest(event, readerDeviceIds, integrated)) {
      unreadSeqs = [];
      clearedBeforeFirst = true;
    }
  }
  if (unreadSeqs.length === 0) return { firstTurnId: null, lastTurnId: null, clearedBeforeFirst };
  return {
    firstTurnId: exchangeStarterAtOrBefore(exchanges, unreadSeqs[0]),
    lastTurnId: exchangeStarterAtOrBefore(exchanges, unreadSeqs[unreadSeqs.length - 1]),
    clearedBeforeFirst,
  };
}

export interface UnreadLandingHint {
  firstTurnId: string | null;
  lastTurnId?: string | null;
  mayBeOlder?: boolean;
}

export function landingTarget(
  exchanges: Exchange[],
  status: ThreadStatus,
  group: LandingGroup,
  changeReady = false,
  unread?: UnreadLandingHint,
): LandingTarget {
  const newestTurnId = newestStarterId(exchanges);
  if (group === 'review') {
    if (changeReady) {
      return { kind: 'turn', eventId: newestProposalTurnId(exchanges) ?? newestTurnId };
    }
    if (unread?.mayBeOlder) {
      return { kind: 'card-not-loaded', newestTurnId };
    }
    if (unread?.firstTurnId) {
      return {
        kind: 'unread-turn',
        eventId: unread.firstTurnId,
        lastEventId: unread.lastTurnId ?? unread.firstTurnId,
      };
    }
    return { kind: 'turn', eventId: newestTurnId };
  }
  const awaitsUser = status === 'waiting_for_user_answer';
  const failed = status === 'failed';
  if (!awaitsUser && !failed) return { kind: 'turn', eventId: newestTurnId };
  for (let i = exchanges.length - 1; i >= 0; i--) {
    const ex = exchanges[i];
    const card = awaitsUser
      ? (dividerStillAwaitsUser(ex) ? exchangeStarterId(ex) : undefined)
      : exchangeError(ex)?.eventId;
    if (card) return { kind: 'card', eventId: card };
  }
  return { kind: 'card-not-loaded', newestTurnId };
}

export function readerHasReached(exchanges: Exchange[], target: LandingTarget, saved: SavedScroll | null): boolean {
  if (!saved || saved.kind === 'offset') return false;
  if (target.kind === 'card-not-loaded' || !target.eventId) return saved.kind === 'live-edge';
  const targetIndex = exchangeIndexHoldingEvent(exchanges, target.eventId);
  if (target.kind === 'unread-turn') {
    const lastIndex = exchangeIndexHoldingEvent(exchanges, target.lastEventId);
    if (targetIndex < 0 || lastIndex < 0) return false;
    if (saved.kind === 'live-edge') {
      const newestId = newestStarterId(exchanges);
      const newestIndex = newestId ? exchangeIndexHoldingEvent(exchanges, newestId) : -1;
      return newestIndex >= 0 && lastIndex === newestIndex;
    }
    const savedIndex = saved.kind === 'row'
      ? exchangeIndexHoldingEvent(exchanges, saved.rowEventId)
      : exchanges.findIndex(ex => exchangeStarterId(ex) === saved.eventId);
    return savedIndex >= targetIndex && savedIndex <= lastIndex;
  }
  if (saved.kind === 'live-edge') return true;
  const savedIndex = saved.kind === 'row'
    ? exchangeIndexHoldingEvent(exchanges, saved.rowEventId)
    : exchanges.findIndex(ex => exchangeStarterId(ex) === saved.eventId);
  return targetIndex >= 0 && savedIndex >= targetIndex;
}

function newestProposalTurnId(exchanges: Exchange[]): string | null {
  for (let i = exchanges.length - 1; i >= 0; i--) {
    const proposed = exchanges[i].steps.some(({ event }) => event.type === 'ChangeProposed' && !!event.change_id);
    const starter = proposed ? exchangeStarterId(exchanges[i]) : undefined;
    if (starter) return starter;
  }
  return null;
}

function newestStarterId(exchanges: Exchange[]): string | null {
  for (let i = exchanges.length - 1; i >= 0; i--) {
    if (exchanges[i].userEvent.type === 'CacheKeepAliveStatusChanged') continue;
    const starter = exchangeStarterId(exchanges[i]);
    if (starter) return starter;
  }
  return null;
}

export function deepLinkAnchorForEvent(
  exchanges: Exchange[],
  eventId: string,
  cacheCards: boolean,
): string | null {
  const exchange = exchanges[exchangeIndexHoldingEvent(exchanges, eventId)];
  if (!exchange) return null;
  if (!cacheCards && exchange.userEvent.type === 'CacheKeepAliveStatusChanged') return null;
  if (stampedEventIds(exchange).includes(eventId)) return eventId;
  const step = exchange.steps.find(({ event }) => event._eventId === eventId);
  if (step && UNANCHORABLE_ASYNC_EVENTS.has(step.event.type)) return null;
  return exchangeStarterId(exchange) ?? null;
}

function exchangeIndexHoldingEvent(exchanges: readonly Exchange[], eventId: string): number {
  for (let i = exchanges.length - 1; i >= 0; i--) {
    const exchange = exchanges[i];
    if (stampedEventIds(exchange).includes(eventId)) return i;
    if (exchange.steps.some(({ event }) => event._eventId === eventId)) return i;
  }
  return -1;
}

export function exchangeChangeId(exchange: Exchange, threadIsCC = true): string | undefined {
  if (isChangeLifecycleEvent(exchange.userEvent)) return exchange.userEvent.change_id;
  if (!threadIsCC) return undefined;
  for (const { event } of exchange.steps) {
    if (event.type === 'ChangeProposed' && event.change_id) return event.change_id;
  }
  return undefined;
}

export type DeepLinkTarget =
  | { kind: 'event'; eventId: string }
  | { kind: 'change'; changeId: string };

export function deepLinkTargetIndex(exchanges: readonly Exchange[], target: DeepLinkTarget): number {
  if (target.kind === 'event') {
    const index = exchangeIndexHoldingEvent(exchanges, target.eventId);
    const holder = exchanges[index];
    if (holder?.continuationFragment && !stampedEventIds(holder).includes(target.eventId)) return -1;
    return index;
  }
  if (!target.changeId) return -1;
  for (let i = exchanges.length - 1; i >= 0; i--) {
    if (exchangeChangeId(exchanges[i]) === target.changeId) return i;
  }
  return -1;
}

export function deepLinkAnchorInThread(
  thread: ThreadState | undefined,
  eventId: string,
  cacheCards: boolean,
): string | null {
  return thread ? deepLinkAnchorForEvent(computeExchanges(thread), eventId, cacheCards) : null;
}
