import { type ThreadAggregate, type ThreadMeta, type ThreadState } from '../thread-events';
import { setDraft, type ComposeDraft } from '../composeDrafts';

interface MakeThreadOverrides extends Partial<Omit<ThreadState, 'meta'>> {
  meta?: Partial<ThreadMeta> & {
    composeText?: string;
    composeImages?: string[];
    composeMode?: ComposeDraft['mode'];
  };
}

export function makeThreadState(id: string, overrides: MakeThreadOverrides = {}): ThreadState {
  const { composeText, composeImages, composeMode, ...metaOverrides } = overrides.meta ?? {};
  if (composeText !== undefined || composeImages !== undefined || composeMode !== undefined) {
    setDraft(id, {
      text: composeText ?? '',
      image_hashes: composeImages ?? [],
      mode: composeMode ?? null,
    });
  }
  return {
    meta: {
      id,
      title: `Thread ${id}`,
      channel: 'chat',
      initiator: 'user',
      saved: false,
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      status: 'idle',
      summaryVersion: 0,
      codingAgentChangeState: { kind: 'none' },
      codingAgentIsExternalRepo: false,
      lastRevivedAt: '',
      messageCount: 0,
      hasResponse: true,
      section: 'archived',
      activeChildrenCount: 0,
      totalChildrenCount: 0,
      blockingDescendantCount: 0, attentionDescendantCount: 0, archivableSubThreadCount: 0,
      state: 'active',
      latestTodoList: null,
      liveEventWaitCount: 0,
      liveEventWaits: [],
      ...metaOverrides,
    },
    events: overrides.events || new Map(),
    streamingBuffer: overrides.streamingBuffer || '',
    eventsLoaded: overrides.eventsLoaded || false,
    eventsLoadFailed: overrides.eventsLoadFailed ?? false,
    hasOlderEvents: overrides.hasOlderEvents,
    lastDbSeq: overrides.lastDbSeq ?? 0,
    pendingUserMessages: overrides.pendingUserMessages || [],
  };
}

export function makeThreadAggregate(
  threadId: string,
  overrides: Partial<ThreadAggregate> = {},
): ThreadAggregate {
  return {
    threadId,
    title: `Thread ${threadId}`,
    channel: 'chat',
    initiator: 'user',
    createdAt: '2026-01-01T00:00:00Z',
    lastActivity: '2026-01-01T00:00:00Z',
    messageCount: 1,
    section: 'inbox',
    status: 'idle',
    summaryVersion: 0,
    activeChildrenCount: 0,
    totalChildrenCount: 0,
    blockingDescendantCount: 0,
    attentionDescendantCount: 0,
    archivableSubThreadCount: 0,
    liveEventWaitCount: 0,
    liveEventWaits: [],
    codingAgentChangeState: { kind: 'none' },
    codingAgentIsExternalRepo: false,
    isSaved: false,
    hasResponse: true,
    lastRevivedAt: null,
    parentThreadId: null,
    parentThreadTitle: null,
    state: 'active',
    ...overrides,
  };
}
