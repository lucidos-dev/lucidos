import { describe, it, expect, beforeEach, vi } from 'vitest';
import { threadMap, focusedThreadId, changes, confirmState, applyNowRequests, discardingCCThreadIds, standingApplyThreadIds, armingStandingApplyThreadIds } from '../store';
import type { ThreadMeta, ThreadState } from '../thread-events';
import type { Change } from '../../api/client';
import { makeThreadState } from './threads-test-helpers';
import { _resetComposeDraftsForTesting, getDraft } from '../composeDrafts';
import { resolveThreadActions, resolveChangeMenuActions, nextCloseLayer, runCloseCascade, discardDraft, type TaggedAction } from './threadActions';
import { ARCHIVE_PINNED_CONFIRM } from './threads';
import {
  pushOverlay,
  removeOverlay,
  topOverlay,
  dismissTopOverlay,
  overlayStack,
  _resetOverlayStackForTesting,
} from '../overlayStack';
import { _resetRowIntentsForTesting } from '../rowIntents';
import { armStandingApply } from './chat-changes';
import { discardCompose, updateCompose } from './compose';

vi.mock('./chat-changes', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./chat-changes')>()),
  armStandingApply: vi.fn(async () => {}),
}));
vi.mock('./compose', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./compose')>();
  return {
    ...actual,
    discardCompose: vi.fn(actual.discardCompose),
    updateCompose: vi.fn(actual.updateCompose),
  };
});

function setThread(state: ThreadState): void {
  threadMap.value = new Map([[state.meta.id, state]]);
}

function pendingChangeRow(threadId: string, extra: Partial<Change> = {}): Change {
  return {
    id: `change-${threadId}`,
    thread_id: threadId,
    status: 'pending',
    file_count: 1,
    requires_restart: false,
    incomplete: false,
    ...extra,
  } as unknown as Change;
}

function kinds(actions: TaggedAction[]): string[] {
  return actions.map((a) => a.kind);
}

beforeEach(() => {
  threadMap.value = new Map();
  focusedThreadId.value = null;
  changes.value = { status: 'loaded', data: [] };
  applyNowRequests.value = new Map();
  discardingCCThreadIds.value = new Set();
  _resetRowIntentsForTesting();
  armingStandingApplyThreadIds.value = new Set();
  standingApplyThreadIds.value = new Set();
  confirmState.value = { visible: false, message: '', okLabel: 'Delete' };
  _resetComposeDraftsForTesting();
  _resetOverlayStackForTesting();
});

function ta(kind: TaggedAction['kind']): TaggedAction {
  return { kind, category: 'close', label: kind, invoke: () => {} };
}

describe('resolveThreadActions', () => {
  it('idle inbox chat → Archive (close) then Pin (save)', () => {
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle' } }));
    const actions = resolveThreadActions('t1');
    expect(kinds(actions)).toEqual(['archive', 'save']);
    expect(actions[0]).toMatchObject({ category: 'close', label: 'Archive' });
    expect(actions[1]).toMatchObject({ category: 'save', label: 'Pin' });
  });

  it('pinned thread shows the Unpin toggle, not Pin', () => {
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle', saved: true } }));
    const actions = resolveThreadActions('t1');
    expect(kinds(actions)).toEqual(['archive', 'unsave']);
    expect(actions[1]).toMatchObject({ category: 'save', label: '✓ Pinned' });
  });

  it('a pinned, settled coding-agent thread with no change offers Archive, standing apply, and Unpin', () => {
    setThread(makeThreadState('t1', { meta: { channel: 'claude_code', section: 'inbox', status: 'idle', saved: true } }));
    expect(kinds(resolveThreadActions('t1'))).toEqual(['archive', 'apply_when_settled', 'unsave']);
  });

  it('offers standing apply on an idle appliable coding-agent thread with no change, but not on external repos', () => {
    setThread(makeThreadState('t1', { meta: { channel: 'claude_code', section: 'inbox', status: 'idle' } }));
    expect(kinds(resolveChangeMenuActions('t1'))).toEqual(['apply_when_settled']);

    setThread(makeThreadState('t2', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentIsExternalRepo: true },
    }));
    expect(kinds(resolveChangeMenuActions('t2'))).toEqual([]);
  });

  it.each(['waiting_for_user_answer', 'failed'] as const)('offers standing apply at %s', (status) => {
    setThread(makeThreadState('t1', { meta: { channel: 'claude_code', status } }));
    expect(kinds(resolveChangeMenuActions('t1'))).toEqual(['apply_when_settled']);
  });

  it('offers standing apply while hardening is still owed', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', status: 'idle', codingAgentChangeState: { kind: 'unproposed', reason: 'hardening_missing' } },
    }));
    expect(kinds(resolveChangeMenuActions('t1'))).toEqual(['apply_when_settled']);
  });

  it('can disarm on an idle coding-agent thread even with no diff', () => {
    setThread(makeThreadState('t1', { meta: { channel: 'claude_code', status: 'idle' } }));
    standingApplyThreadIds.value = new Set(['t1']);
    expect(resolveChangeMenuActions('t1')).toMatchObject([
      { kind: 'apply_when_settled', label: 'Applying on settle' },
    ]);
  });

  it.each(['failed', 'paused', 'idle'] as const)('keeps an armed standing apply disarmable alongside immediate Apply when %s', (status) => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', status, codingAgentChangeState: { kind: 'proposed', requires_restart: false } },
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1', { id: 'c1' })] };
    standingApplyThreadIds.value = new Set(['t1']);
    expect(kinds(resolveChangeMenuActions('t1'))).toEqual(['apply', 'apply_when_settled', 'hold', 'discard']);
  });

  it.each(['integrated_into_parent', 'carried_by_successor'] as const)('does not offer to arm work marked %s', (reason) => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', status: 'running', codingAgentChangeState: { kind: 'unproposed', reason } },
    }));
    expect(resolveChangeMenuActions('t1')).toEqual([]);
  });

  it('a parked coding-agent thread with held work is not offered Archive', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'unproposed', reason: null }, liveEventWaitCount: 1 },
    }));
    expect(kinds(resolveThreadActions('t1'))).toEqual(['apply_when_settled', 'save']);
  });

  it('a parked external-repo coding-agent thread with a diff keeps Archive', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentKind: 'external', codingAgentChangeState: { kind: 'unproposed', reason: null }, liveEventWaitCount: 1 },
    }));
    expect(kinds(resolveThreadActions('t1'))).toContain('archive');
  });

  it('a parked coding-agent thread with no diff keeps Archive', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'none' }, liveEventWaitCount: 1 },
    }));
    expect(kinds(resolveThreadActions('t1'))).toContain('archive');
  });

  it('CC thread with a pending change → Discard (close) + Apply (primary) + Hold + Pin', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }},
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };
    const actions = resolveThreadActions('t1');
    expect(kinds(actions)).toEqual(['discard', 'apply', 'hold', 'save']);
    expect(actions.find((a) => a.kind === 'apply')).toMatchObject({ category: 'primary', label: 'Apply' });
    expect(actions.find((a) => a.kind === 'discard')).toMatchObject({ category: 'close', label: 'Discard' });
    expect(actions.find((a) => a.kind === 'hold')).toMatchObject({ category: 'close', label: 'Hold…' });
  });

  it('a running sub-thread does not withhold Apply or Discard; an event wait swaps them for the standing apply', () => {
    const parent = makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }, activeChildrenCount: 2 },
    });
    setThread(parent);
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };
    expect(kinds(resolveThreadActions('t1'))).toEqual(['discard', 'apply', 'hold', 'save']);

    setThread(makeThreadState('t1', {
      meta: { ...parent.meta, liveEventWaitCount: 1 },
    }));
    expect(kinds(resolveThreadActions('t1'))).toEqual(['apply_when_settled', 'save']);
  });

  it('every close and change action describes itself beyond its label', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }},
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };
    const changeActions = resolveThreadActions('t1');
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle' } }));
    const archive = resolveThreadActions('t1').filter((a) => a.kind === 'archive');
    for (const action of [...changeActions.filter((a) => a.category !== 'save'), ...archive]) {
      expect(action.tooltip, action.kind).toBeTruthy();
      expect(action.tooltip?.toLowerCase(), action.kind).not.toBe(action.label.toLowerCase());
    }
    expect(archive).toHaveLength(1);
  });

  it('Apply gets a compact "Apply*" marker for a restart-requiring change (restart is the separate switch)', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }},
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1', { requires_restart: true })] };
    const apply = resolveThreadActions('t1').find((a) => a.kind === 'apply');
    expect(apply?.label).toBe('Apply*');
    expect(apply?.tooltip).toContain('new engine version');
  });

  it('external-repo CC swaps the change layer for Archive', () => {
    setThread(makeThreadState('t1', {
      meta: {
        channel: 'claude_code',
        section: 'inbox',
        status: 'idle',
        codingAgentChangeState: { kind: 'proposed', requires_restart: false },
        codingAgentIsExternalRepo: true,
      },
    }));
    const actions = resolveThreadActions('t1');
    expect(kinds(actions)).toEqual(['archive', 'save']);
  });

  describe('the standing apply is withheld where Lucidos never applies', () => {
    const externalFacts: [string, Partial<ThreadMeta>][] = [
      ['by coding-agent kind', { codingAgentKind: 'external' }],
      ['by the legacy external-repo flag', { codingAgentIsExternalRepo: true }],
    ];
    for (const status of ['running', 'paused'] as const) {
      for (const [label, meta] of externalFacts) {
        it(`withholds it from a ${status} external-repo thread, ${label}`, () => {
          setThread(makeThreadState('t1', {
            meta: { channel: 'claude_code', section: 'inbox', status, ...meta },
          }));
          expect(kinds(resolveThreadActions('t1'))).not.toContain('apply_when_settled');
        });
      }

      it(`still offers it on a ${status} Lucidos-source thread`, () => {
        setThread(makeThreadState('t1', {
          meta: { channel: 'claude_code', section: 'inbox', status, codingAgentKind: 'lucidos' },
        }));
        expect(kinds(resolveThreadActions('t1'))).toContain('apply_when_settled');
      });
    }

    it('still offers it on an app thread, which Lucidos does apply', () => {
      setThread(makeThreadState('t1', {
        meta: {
          channel: 'claude_code',
          section: 'inbox',
          status: 'running',
          codingAgentKind: 'app',
        },
      }));
      expect(kinds(resolveThreadActions('t1'))).toContain('apply_when_settled');
    });

    it('withholds it before the thread has ever proposed anything', () => {
      setThread(makeThreadState('t1', {
        meta: {
          channel: 'claude_code',
          section: 'inbox',
          status: 'running',
          codingAgentChangeState: { kind: 'none' },
          codingAgentKind: 'external',
        },
      }));
      expect(kinds(resolveThreadActions('t1'))).toEqual(['save']);
    });
  });

  it('an unsent draft is the front-most close action', () => {
    setThread(makeThreadState('t1', {
      meta: { section: 'inbox', status: 'idle', composeText: 'half a thought' },
    }));
    const actions = resolveThreadActions('t1');
    expect(kinds(actions)).toEqual(['discard_draft', 'archive', 'save']);
    expect(actions[0]).toMatchObject({ category: 'close', label: 'Discard draft' });
  });

  it('draft discard is offered even while the thread is live (mid-turn)', () => {
    setThread(makeThreadState('t1', {
      meta: { section: 'inbox', status: 'running', composeText: 'typing while it works' },
    }));
    expect(kinds(resolveThreadActions('t1'))).toEqual(['discard_draft', 'save']);
  });

  it('composing draft does not offer the save toggle', () => {
    setThread(makeThreadState('t1', {
      meta: { state: 'composing', section: 'inbox', status: 'idle', composeText: 'half a thought' },
    }));
    const actions = resolveThreadActions('t1');
    expect(kinds(actions)).toEqual(['discard_draft', 'archive']);
    expect(kinds(actions)).not.toContain('save');
    expect(kinds(actions)).not.toContain('unsave');
  });

  it('composing coding-agent draft does not offer standing apply', () => {
    setThread(makeThreadState('t1', {
      meta: { state: 'composing', channel: 'claude_code', section: 'inbox', status: 'idle', composeText: 'half a thought' },
    }));
    expect(kinds(resolveThreadActions('t1'))).not.toContain('apply_when_settled');
  });

  it('archived coding-agent thread does not offer standing apply unless already armed', () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'archived', status: 'idle' },
    }));
    expect(kinds(resolveThreadActions('t1'))).toEqual(['save']);

    standingApplyThreadIds.value = new Set(['t1']);
    expect(kinds(resolveThreadActions('t1'))).toEqual(['save', 'apply_when_settled']);
  });

  it('leaves Hold to the thread menu on an idle thread with no change', () => {
    setThread(makeThreadState('t1', { meta: { channel: 'claude_code', section: 'inbox', status: 'idle' } }));
    expect(kinds(resolveThreadActions('t1'))).toEqual(['archive', 'apply_when_settled', 'save']);
  });

  it('returns [] for an unknown thread', () => {
    expect(resolveThreadActions('nope')).toEqual([]);
  });
});

describe('resolveChangeMenuActions', () => {
  function proposedCcThread(extra: Partial<ThreadMeta> = {}): void {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }, ...extra },
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };
  }

  it('lists Apply, then Hold, then Discard for a pending change, and nothing else', () => {
    proposedCcThread();
    expect(kinds(resolveChangeMenuActions('t1'))).toEqual(['apply', 'hold', 'discard']);
  });

  it('offers the standing apply while an event wait withholds Apply', () => {
    proposedCcThread({ liveEventWaitCount: 1 });
    expect(kinds(resolveChangeMenuActions('t1'))).toEqual(['apply_when_settled']);
  });

  it('drops the standing apply while its own request is in flight', () => {
    proposedCcThread({ liveEventWaitCount: 1 });
    armingStandingApplyThreadIds.value = new Set(['t1']);
    expect(resolveChangeMenuActions('t1')).toEqual([]);
  });

  it('is empty for a thread with no change', () => {
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle' } }));
    expect(resolveChangeMenuActions('t1')).toEqual([]);
  });

  it('is empty while an apply is in flight', () => {
    proposedCcThread();
    applyNowRequests.value = new Map([['t1', null]]);
    expect(resolveChangeMenuActions('t1')).toEqual([]);
  });

  it('is empty while a discard is in flight', () => {
    proposedCcThread();
    discardingCCThreadIds.value = new Set(['t1']);
    expect(resolveChangeMenuActions('t1')).toEqual([]);
  });
});

describe('overlayStack', () => {
  it('is LIFO; top reflects the most recent push', () => {
    pushOverlay({ id: 'a', dismiss: () => {}, hasPanel: true });
    pushOverlay({ id: 'b', dismiss: () => {}, hasPanel: true });
    expect(topOverlay()?.id).toBe('b');
    removeOverlay('b');
    expect(topOverlay()?.id).toBe('a');
  });

  it('dismissTopOverlay calls the top entry dismiss and reports whether one existed', () => {
    let dismissed = '';
    pushOverlay({ id: 'a', dismiss: () => { dismissed = 'a'; }, hasPanel: true });
    pushOverlay({ id: 'b', dismiss: () => { dismissed = 'b'; }, hasPanel: true });
    expect(dismissTopOverlay()).toBe(true);
    expect(dismissed).toBe('b');
    _resetOverlayStackForTesting();
    expect(dismissTopOverlay()).toBe(false);
  });

  it('re-pushing the same id replaces rather than duplicates', () => {
    pushOverlay({ id: 'a', dismiss: () => {}, hasPanel: true });
    pushOverlay({ id: 'a', dismiss: () => {}, hasPanel: true });
    expect(overlayStack.value.filter((e) => e.id === 'a')).toHaveLength(1);
  });
});

describe('nextCloseLayer', () => {
  it('draft is the front-most layer', () => {
    expect(nextCloseLayer([ta('discard_draft'), ta('archive'), ta('save')])).toBe('draft');
  });

  it('change layer (discard/apply) wins when no draft', () => {
    expect(nextCloseLayer([ta('discard'), ta('apply'), ta('save')])).toBe('change');
  });

  it('archive when no draft or change', () => {
    expect(nextCloseLayer([ta('archive'), ta('save')])).toBe('archive');
  });

  it('null when only the save toggle is available', () => {
    expect(nextCloseLayer([ta('save')])).toBeNull();
    expect(nextCloseLayer([])).toBeNull();
  });
});

describe('runCloseCascade no-op gates', () => {
  it('no-ops with no focused thread (does not open a confirm)', async () => {
    await runCloseCascade();
    expect(confirmState.value.visible).toBe(false);
  });

  it('no-ops while a layer is still resolving in-flight', async () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }},
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };
    focusedThreadId.value = 't1';
    applyNowRequests.value = new Map([['t1', null]]);

    await runCloseCascade();
    expect(confirmState.value.visible).toBe(false);
  });

  it('archiving a pinned thread asks first, saying that it unpins', async () => {
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle', saved: true } }));
    focusedThreadId.value = 't1';

    const pending = runCloseCascade();
    await Promise.resolve();
    expect(confirmState.value.visible).toBe(true);
    expect(confirmState.value.message).toBe(ARCHIVE_PINNED_CONFIRM);
    expect(confirmState.value.okLabel).toBe('Archive');
    confirmState.value.resolve?.(false);
    await pending;
  });

  it('opens the apply/discard choice for a thread with a pending change', async () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }},
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };
    focusedThreadId.value = 't1';

    void runCloseCascade();
    await Promise.resolve();
    expect(confirmState.value.visible).toBe(true);
    expect(confirmState.value.okLabel).toBe('Apply');
    expect(confirmState.value.extraAction?.label).toBe('Discard');
    confirmState.value.resolve?.(false);
  });
});

describe('the standing apply and the draft clear act on the thread they name', () => {
  it('arms the standing apply against the change the thread shows, not a later one', async () => {
    setThread(makeThreadState('t1', {
      meta: { channel: 'claude_code', section: 'inbox', status: 'idle', codingAgentChangeState: { kind: 'proposed', requires_restart: false }, liveEventWaitCount: 1 },
    }));
    changes.value = { status: 'loaded', data: [pendingChangeRow('t1')] };

    const standing = resolveThreadActions('t1').find((a) => a.kind === 'apply_when_settled');
    await standing?.invoke();

    expect(armStandingApply).toHaveBeenCalledWith('t1', 'change-t1');
  });

  it('clears an active thread draft through updateCompose, never discarding its compose state', async () => {
    vi.useFakeTimers();
    try {
      vi.mocked(discardCompose).mockClear();
      vi.mocked(updateCompose).mockClear();
      setThread(makeThreadState('t1', { meta: { state: 'active', section: 'inbox', status: 'idle', composeText: 'drop me' } }));
      const p = discardDraft('t1');
      await Promise.resolve();
      confirmState.value.resolve?.(true);
      expect(await p).toBe(true);

      expect(discardCompose).not.toHaveBeenCalled();
      expect(updateCompose).toHaveBeenCalledWith('t1', { text: '', image_hashes: [] });
    } finally {
      vi.clearAllTimers();
      vi.useRealTimers();
    }
  });
});

describe('discardDraft (confirm lives on the action)', () => {
  it('always opens the discard confirm before dropping anything', async () => {
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle', composeText: 'half a thought' } }));
    void discardDraft('t1');
    await Promise.resolve();
    expect(confirmState.value.visible).toBe(true);
    expect(confirmState.value.message).toBe('Discard this unsent draft?');
    expect(confirmState.value.okLabel).toBe('Discard');
    confirmState.value.resolve?.(false);
  });

  it('returns false and keeps the draft when the user cancels', async () => {
    setThread(makeThreadState('t1', { meta: { state: 'active', section: 'inbox', status: 'idle', composeText: 'keep me' } }));
    const p = discardDraft('t1');
    await Promise.resolve();
    confirmState.value.resolve?.(false);
    expect(await p).toBe(false);
    expect(getDraft('t1').text).toBe('keep me');
  });

  it('returns true and clears the draft when the user confirms', async () => {
    vi.useFakeTimers();
    try {
      setThread(makeThreadState('t1', { meta: { state: 'active', section: 'inbox', status: 'idle', composeText: 'drop me' } }));
      const p = discardDraft('t1');
      await Promise.resolve();
      confirmState.value.resolve?.(true);
      expect(await p).toBe(true);
      expect(getDraft('t1').text).toBe('');
    } finally {
      vi.clearAllTimers();
      vi.useRealTimers();
    }
  });

  it('the discard_draft action routes through the same confirm as the cascade', async () => {
    setThread(makeThreadState('t1', { meta: { section: 'inbox', status: 'idle', composeText: 'half a thought' } }));
    const action = resolveThreadActions('t1').find((a) => a.kind === 'discard_draft');
    void action?.invoke();
    await Promise.resolve();
    expect(confirmState.value.visible).toBe(true);
    expect(confirmState.value.okLabel).toBe('Discard');
    confirmState.value.resolve?.(false);
  });
});
