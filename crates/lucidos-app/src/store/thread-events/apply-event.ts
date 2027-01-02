import { KEEP_ALIVE_ENDING_EVENT_TYPES, KEEP_ALIVE_IDLE_REASON } from '@lucidos/engine-constants';
import { eventWaitProjection } from './event-waits';
import { isSideQuestionEvent, type StoredEvent, type ThreadEvent, type TransientEvent } from './thread-event-types';
import { applyAggregateToThread, terminalProjection, updatesLastActivity, type ThreadAggregate, type ThreadState } from './thread-meta';

export function isCacheKeepAliveAnchor(event: StoredEvent): boolean {
  return event.type === 'PromptInjected'
    && event.origin?.kind === 'engine'
    && event.origin.reason.kind === 'cache_keep_alive';
}

export const KEEP_ALIVE_VISIBLE_CARDS: ReadonlySet<string> = new Set(KEEP_ALIVE_ENDING_EVENT_TYPES);

export function isCacheKeepAliveIdle(event: StoredEvent): boolean {
  return event.type === 'CodingAgentIdled' && event.reason === KEEP_ALIVE_IDLE_REASON;
}

function isKeepAliveTurnEvent(thread: ThreadState, event: StoredEvent): boolean {
  if (isCacheKeepAliveAnchor(event) || isCacheKeepAliveIdle(event)) return true;
  const req = requestEventIdOf(event);
  if (req === undefined || !thread.keepAliveAnchorIds?.has(req)) return false;
  if (!KEEP_ALIVE_VISIBLE_CARDS.has(event.type)) return true;
  thread.keepAliveAnchorIds.delete(req);
  return false;
}

export function requestEventIdOf(event: { type: string }): string | undefined {
  return (event as { request_event_id?: string }).request_event_id;
}

export function isCallerUtterance(event: { type: string; voice_session_id?: string }): boolean {
  if (event.type === 'SpokenMessageReceived') return true;
  return event.type === 'MessageReceived' && !!event.voice_session_id;
}

const UNCLAIMED_UTTERANCE_MEMORY = 8;

function claimKey(text: string | undefined): string | undefined {
  const trimmed = text?.trim();
  return trimmed ? trimmed : undefined;
}

export function claimUtteranceRows(thread: ThreadState): void {
  const owed = thread.unclaimedUtterances;
  if (!owed || owed.length === 0) return;
  const rows = thread.liveUtterances ?? [];
  let kept = [...rows];
  const unmatched: string[] = [];
  for (const words of owed) {
    const at = kept.findIndex(row => claimKey(row.text) === words);
    if (at === -1) unmatched.push(words);
    else kept.splice(at, 1);
    kept = kept.filter(row => !isEarlierInStretch(row.text, words));
  }
  thread.unclaimedUtterances = unmatched.slice(-UNCLAIMED_UTTERANCE_MEMORY);
  if (kept.length !== rows.length) thread.liveUtterances = kept;
}

function isEarlierInStretch(text: string | undefined, landed: string): boolean {
  const words = claimKey(text);
  return words !== undefined && words.length < landed.length && landed.startsWith(words);
}

export function recordCallerUtterance(thread: ThreadState, text: string): void {
  const words = claimKey(text);
  if (!words) return;
  thread.unclaimedUtterances = [...(thread.unclaimedUtterances ?? []), words];
  claimUtteranceRows(thread);
}

export function offerCallerUtterance(thread: ThreadState, text: string): void {
  const words = claimKey(text);
  const rows = thread.liveUtterances;
  if (!words || !rows || rows.length === 0) return;
  const at = rows.findIndex(row => claimKey(row.text) === words);
  if (at !== -1) thread.liveUtterances = rows.filter((_, i) => i !== at);
}

export interface HandleEventResult {
  applied: boolean;
  metaChanged: boolean;
  clearedPendingUserMessage: boolean;
  retiredUnsentEventId?: string;
}

export function retireUnsentExchange(thread: ThreadState, eventId: string): boolean {
  const seq = thread.unsentMessageSeqs?.get(eventId);
  if (seq === undefined) return false;
  thread.unsentMessageSeqs!.delete(eventId);
  const events = new Map(thread.events);
  events.delete(seq);
  events.delete(seq + 1);
  thread.events = events;
  return true;
}

export function handleEvent(
  threadMap: Map<string, ThreadState>,
  threadId: string,
  seq: number | null,
  event: ThreadEvent | TransientEvent,
  created?: string,
  eventId?: string,
  aggregate?: ThreadAggregate,
): HandleEventResult {
  const thread = threadMap.get(threadId);
  if (!thread) return { applied: false, metaChanged: false, clearedPendingUserMessage: false };

  let metaChanged = false;
  let clearedPendingUserMessage = false;
  let retiredUnsentEventId: string | undefined;

  if (seq !== null && !thread.events.has(seq)
    && event.type === 'QueuedMessageRemoved' && thread.pendingUserMessages.length > 0) {
    const before = thread.pendingUserMessages.length;
    thread.pendingUserMessages = thread.pendingUserMessages.filter(
      p => p.eventId !== event.removed_message_id,
    );
    if (thread.pendingUserMessages.length < before) {
      clearedPendingUserMessage = true;
    }
  }

  if (aggregate) {
    const prevStatus = thread.meta.status;
    if (applyAggregateToThread(thread, aggregate)) metaChanged = true;
    if (thread.meta.status === 'running' && prevStatus !== 'running' && created) {
      thread.meta.lastRevivedAt = created;
      metaChanged = true;
    }
  }

  if (seq !== null) {
    if (thread.events.has(seq)) return { applied: false, metaChanged, clearedPendingUserMessage: false };
    if (!created) {
      console.warn(`[handleEvent] persisted event ${event.type} (seq=${seq}) missing created timestamp — this indicates a backend bug`);
    }
    if (event.type === 'MessageReceived' && seq > 0 && eventId && retireUnsentExchange(thread, eventId)) {
      retiredUnsentEventId = eventId;
    }
    const stored: StoredEvent = { ...(event as ThreadEvent), created, ...(eventId ? { _eventId: eventId } : {}) };
    thread.events.set(seq, stored);
    if (!isSideQuestionEvent(event) && event.type !== 'ScriptTriggerRetryFinished' && event.type !== 'SupersededRunFailed') thread.streamingBuffer = '';
    if (isCacheKeepAliveAnchor(stored) && eventId) {
      (thread.keepAliveAnchorIds ??= new Set()).add(eventId);
    }
    if (created && updatesLastActivity(event.type) && !isKeepAliveTurnEvent(thread, stored)) {
      thread.meta.updatedAt = created;
    }
    if (isCallerUtterance(event)) {
      recordCallerUtterance(thread, (event as { text?: string }).text ?? '');
    }
    if (event.type === 'SpokenReplyGenerated') thread.liveReply = undefined;
    if (event.type === 'VoiceSessionEnded') {
      if (thread.liveUtterances?.length) thread.liveUtterances = [];
      thread.liveReply = undefined;
      thread.unclaimedUtterances = [];
    }
    if ((event.type === 'MessageReceived' || event.type === 'PromptInjected' || event.type === 'UserOnlyMessagePosted' || event.type === 'CodingAgentCommandReceived') && thread.pendingUserMessages.length > 0) {
      if (eventId) {
        const idx = thread.pendingUserMessages.findIndex(p => p.eventId === eventId);
        if (idx !== -1) {
          thread.pendingUserMessages.splice(idx, 1);
          clearedPendingUserMessage = true;
        }
      } else {
        thread.pendingUserMessages.shift();
        clearedPendingUserMessage = true;
      }
    }
    const parkedStarter = event.type === 'HookStartParked'
      ? event.starter_id
      : event.type === 'UserQuestionAsked' ? event.hook_input?.starter_id : undefined;
    if (parkedStarter) {
      const idx = thread.pendingUserMessages.findIndex(p => p.eventId === parkedStarter);
      if (idx !== -1) {
        thread.pendingUserMessages.splice(idx, 1);
        clearedPendingUserMessage = true;
      }
    }
    if (event.type === 'UserQuestionAnswered' && event.answer.kind === 'FreeText' && thread.pendingUserMessages.length > 0) {
      const text = event.answer.text;
      const idx = thread.pendingUserMessages.findIndex(p => p.text === text);
      if (idx !== -1) {
        thread.pendingUserMessages.splice(idx, 1);
        clearedPendingUserMessage = true;
      }
    }
    if (event.type === 'TodoListWritten') {
      thread.meta.latestTodoList = event.items;
      thread.meta.latestTodoNotes = event.notes ?? null;
      metaChanged = true;
    }
    if (eventWaitProjection(thread.meta, event)) {
      metaChanged = true;
    }
    if (terminalProjection(thread.meta, event, seq)) {
      metaChanged = true;
    }
  } else {
    if ('text' in event && typeof event.text === 'string') {
      thread.streamingBuffer = event.text;
    }
    if (created && event.type !== 'ChildrenCountChanged' && event.type !== 'CodingAgentDiffChanged') {
      thread.meta.updatedAt = created;
    }
  }
  return { applied: true, metaChanged, clearedPendingUserMessage, retiredUnsentEventId };
}
