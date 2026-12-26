
import { describe, it, expect, beforeEach } from 'vitest';
import { composingThreads, keptThreads } from './ThreadDrawer';
import type { ThreadState, ThreadMeta } from '../../store/thread-events';
import { _resetComposeDraftsForTesting, setDraft, type ComposeDraft } from '../../store/composeDrafts';

interface MakeThreadOpts extends Partial<ThreadMeta> {
  composeText?: string;
  composeImages?: string[];
  composeMode?: ComposeDraft['mode'];
}

beforeEach(() => {
  _resetComposeDraftsForTesting();
});

function makeThread(id: string, overrides: MakeThreadOpts = {}): ThreadState {
  const { composeText, composeImages, composeMode, ...metaOverrides } = overrides;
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
      title: 'Test Thread',
      channel: 'chat',
      initiator: 'user',
      saved: false,
      createdAt: '2026-05-01T00:00:00Z',
      updatedAt: '2026-05-01T00:00:00Z',
      status: 'idle',
      summaryVersion: 0,
      codingAgentChangeState: { kind: 'none' },
      codingAgentIsExternalRepo: false,
      lastRevivedAt: '',
      messageCount: 1,
      section: 'inbox',
      activeChildrenCount: 0,
      totalChildrenCount: 0,
      blockingDescendantCount: 0, attentionDescendantCount: 0, archivableSubThreadCount: 0,
      state: 'active',
      latestTodoList: null,
      liveEventWaitCount: 0,
      liveEventWaits: [],
      ...metaOverrides,
    },
    events: new Map(),
    streamingBuffer: '',
    eventsLoaded: false,
    eventsLoadFailed: false,
    lastDbSeq: 0,
    pendingUserMessages: [],
  };
}

function asMap(threads: ThreadState[]): Map<string, ThreadState> {
  return new Map(threads.map(t => [t.meta.id, t]));
}

describe('keptThreads', () => {
  it.each(['composing', 'active'] as const)('includes text or image drafts in a %s thread', (state) => {
    const text = makeThread('text', { state, composeText: 'hello' });
    const image = makeThread('image', { state, composeImages: ['data:image/png;base64,xxx'] });
    const empty = makeThread('empty', { state });
    expect(keptThreads(asMap([text, image, empty])).map(t => t.meta.id).sort()).toEqual(['image', 'text']);
  });

  it('excludes discarded, archived and held threads even with pins and drafts', () => {
    const discarded = makeThread('discarded', { state: 'discarded', saved: true, composeText: 'orphan' });
    const archived = makeThread('archived', { section: 'archived', saved: true, composeText: 'old draft' });
    const held = makeThread('held', {
      saved: true, composeText: 'later', hold: { reason: 'Waiting', root_thread_id: 'held', placed_at: '2026-05-01T00:00:00Z' },
    });
    expect(keptThreads(asMap([discarded, archived, held]))).toEqual([]);
  });

  it('puts composing threads first, then drafts on existing threads, each group by updatedAt desc', () => {
    const oldNew = makeThread('old-new', { state: 'composing', composeText: 'a', updatedAt: '2026-05-01T00:00:00Z' });
    const freshDraft = makeThread('fresh-draft', { state: 'active', composeText: 'x', updatedAt: '2026-05-04T00:00:00Z' });
    const oldDraft = makeThread('old-draft', { state: 'active', composeText: 'y', updatedAt: '2026-05-02T00:00:00Z' });
    const freshNew = makeThread('fresh-new', { state: 'composing', composeText: 'b', updatedAt: '2026-05-03T00:00:00Z' });
    const result = keptThreads(asMap([oldNew, freshDraft, oldDraft, freshNew]));
    expect(result.map(t => t.meta.id)).toEqual(['fresh-new', 'old-new', 'fresh-draft', 'old-draft']);
  });
});

describe('composingThreads', () => {
  it('excludes composing threads with no text and no images', () => {
    const composing = makeThread('a', { state: 'composing' });
    expect(composingThreads(asMap([composing]))).toEqual([]);
  });

  it('includes composing threads with composeText', () => {
    const composing = makeThread('a', { state: 'composing', composeText: 'hi' });
    const result = composingThreads(asMap([composing]));
    expect(result.map(t => t.meta.id)).toEqual(['a']);
  });

  it('includes composing threads with only images', () => {
    const composing = makeThread('a', {
      state: 'composing',
      composeImages: ['data:image/png;base64,xxx'],
    });
    const result = composingThreads(asMap([composing]));
    expect(result.map(t => t.meta.id)).toEqual(['a']);
  });

  it('excludes non-composing threads', () => {
    const active = makeThread('a', { state: 'active', composeText: 'follow-up' });
    const discarded = makeThread('b', { state: 'discarded', composeText: 'orphan' });
    expect(composingThreads(asMap([active, discarded]))).toEqual([]);
  });

  it('sorts composing threads by updatedAt desc', () => {
    const old = makeThread('old', { state: 'composing', composeText: 'a', updatedAt: '2026-05-01T00:00:00Z' });
    const fresh = makeThread('fresh', { state: 'composing', composeText: 'b', updatedAt: '2026-05-04T00:00:00Z' });
    const result = composingThreads(asMap([old, fresh]));
    expect(result.map(t => t.meta.id)).toEqual(['fresh', 'old']);
  });

  it('excludes composing threads whose only text is whitespace', () => {
    const composing = makeThread('a', { state: 'composing', composeText: '   \n\t' });
    expect(composingThreads(asMap([composing]))).toEqual([]);
  });
});
