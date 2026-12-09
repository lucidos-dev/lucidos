import { describe, it, expect, vi, beforeEach } from 'vitest';

vi.mock('../../store/actions/threads', () => ({
  focusThreadOrBootstrap: vi.fn(),
}));

import { openChangeThread, applyBlockedReason, changeRowActions, rowActionLayout, pendingSections, THREAD_UNSETTLED_TIP } from './ChangesView';
import { focusThreadOrBootstrap } from '../../store/actions/threads';
import type { Change } from '../../api/client';
import exchangeSource from '../chat/ChatExchange.tsx?raw';
import scrollLinkSource from '../chat/scrollLink.ts?raw';

function makeChange(over: Partial<Change> = {}): Change {
  return {
    id: 'change-1',
    request_id: '00000000-0000-0000-0000-000000000000',
    thread_id: 'thread-uuid-1',
    thread_title: null,
    branch_name: 'b',
    repo_root: '/r',
    description: 'desc',
    file_count: 1,
    files: ['a.rs'],
    requires_restart: false,
    hardened: true,
    needs_hardening: false,
    apply_ready: true,
    status: 'pending',
    created_at: '2026-01-01T00:00:00Z',
    resolved_at: null,
    pre_merge_sha: null,
    post_merge_sha: null,
    commits: [],
    summary: null,
    incomplete: false,
    ...over,
  };
}

describe('openChangeThread', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('routes through focusThreadOrBootstrap, deep-linking to the change\'s own diff event', () => {
    openChangeThread(makeChange({ thread_id: 'thread-uuid-1', id: 'change-7' }));
    expect(focusThreadOrBootstrap).toHaveBeenCalledWith('thread-uuid-1', { targetChangeId: 'change-7' });
  });

  it('uses the same change-id attribute at the exchange and the scroll target', () => {
    const stamp = exchangeSource.match(/\b(data-[\w-]+)\s*=\s*\{changeId\b/)?.[1];
    const selectorAttribute = scrollLinkSource.match(/\[([\w-]+)="\$\{CSS\.escape\(changeId\)\}/)?.[1];
    expect(stamp).toBe('data-change-id');
    expect(selectorAttribute).toBe(stamp);
  });

  it('is a no-op when the change has no originating thread', () => {
    openChangeThread(makeChange({ thread_id: null }));
    expect(focusThreadOrBootstrap).not.toHaveBeenCalled();
  });
});

describe('applyBlockedReason — the UI mirror of the server-side Apply gates', () => {
  it('allows Apply on an ordinary pending change', () => {
    expect(applyBlockedReason(makeChange())).toBeNull();
  });

  it('blocks Apply while the coding agent is still working', () => {
    expect(applyBlockedReason(makeChange({ thread_unsettled: true, apply_ready: false }))).toBe(THREAD_UNSETTLED_TIP);
  });

  it('blocks Apply on a change reconciled to zero files, steering to Discard', () => {
    const reason = applyBlockedReason(makeChange({ file_count: 0, files: [] }));
    expect(reason).toBe('This change has no file changes left — discard it');
  });

  it('reports the live thread first when a change is both empty and mid-turn', () => {
    const reason = applyBlockedReason(makeChange({ file_count: 0, thread_unsettled: true, apply_ready: false }));
    expect(reason).toBe(THREAD_UNSETTLED_TIP);
  });
});

describe('changeRowActions: never a disabled change action', () => {
  it('offers the standing apply, and only that, while the thread is settling', () => {
    const actions = changeRowActions(
      makeChange({ thread_unsettled: true, apply_ready: false, thread_settling: true }),
      false,
    );
    expect(actions.map((a) => a.kind)).toEqual(['standing']);
    expect(actions[0]).toMatchObject({ label: 'Apply on settle' });
  });

  it('flips the standing face to a cancel once armed', () => {
    const [action] = changeRowActions(
      makeChange({ thread_unsettled: true, apply_ready: false, thread_settling: true }),
      true,
    );
    expect(action).toMatchObject({ kind: 'standing', label: '✓ Applying on settle' });
  });

  it('can arm and disarm a change whose thread is parked on a question', () => {
    const parked = makeChange({ thread_unsettled: true, apply_ready: false, thread_settling: false });
    expect(changeRowActions(parked, false)).toEqual([expect.objectContaining({ kind: 'standing', label: 'Apply on settle' })]);
    expect(changeRowActions(parked, true)).toEqual([expect.objectContaining({ kind: 'standing', label: '✓ Applying on settle' })]);
  });

  it('keeps an armed standing apply disarmable even when immediate Apply is offered', () => {
    const settled = makeChange({ thread_unsettled: false, apply_ready: true, thread_settling: false });
    const actions = changeRowActions(settled, true);
    expect(actions.map((a) => a.kind)).toEqual(['standing', 'discard', 'apply']);
    const layout = rowActionLayout(actions);
    expect(layout.kind).toBe('split');
    if (layout.kind === 'split') {
      expect(layout.menu.map((a) => a.kind)).toEqual(['standing', 'discard']);
    }
  });

  it('offers nothing on a change whose apply is resolving merge conflicts', () => {
    const resolving = makeChange({ thread_unsettled: true, apply_ready: false, thread_settling: true, resolving_conflict: true });
    expect(changeRowActions(resolving, false)).toEqual([]);
  });

  it('drops Apply for an emptied change and keeps Discard, which resolves it', () => {
    const actions = changeRowActions(makeChange({ file_count: 0 }), false);
    expect(actions.map((a) => a.kind)).toEqual(['discard']);
  });

  it('offers Discard and Apply on an ordinary settled change, never Hold', () => {
    const actions = changeRowActions(makeChange(), false);
    expect(actions.map((a) => a.kind)).toEqual(['discard', 'apply']);
    expect(actions[1]).toMatchObject({ label: 'Apply' });
  });

  it('marks a restart-requiring Apply, as the old row did', () => {
    const actions = changeRowActions(makeChange({ requires_restart: true }), false);
    expect(actions[1]).toMatchObject({ kind: 'apply', label: 'Apply*' });
  });

  it('offers only Discard on an emptied change', () => {
    const emptied = makeChange({ file_count: 0 });
    expect(changeRowActions(emptied, false).map((a) => a.kind)).toEqual(['discard']);
  });

});

describe('rowActionLayout', () => {
  it('folds Discard behind the Apply caret', () => {
    const layout = rowActionLayout(changeRowActions(makeChange({ requires_restart: true }), false));
    expect(layout).toMatchObject({ kind: 'split', primary: { kind: 'apply', label: 'Apply*' } });
    expect(layout.kind === 'split' && layout.menu.map((a) => a.kind)).toEqual(['discard']);
  });

  it('keeps plain buttons where there is no Apply', () => {
    const emptied = rowActionLayout(changeRowActions(makeChange({ file_count: 0 }), false));
    expect(emptied).toEqual({ kind: 'flat', buttons: [{ kind: 'discard' }] });
    const working = makeChange({ thread_unsettled: true, apply_ready: false, thread_settling: true });
    expect(rowActionLayout(changeRowActions(working, false)).kind).toBe('flat');
  });
});

describe('pendingSections: Ready, then Not finished', () => {
  const settled = makeChange({ id: 'a', thread_id: 't-a' });
  const settling = makeChange({ id: 'b', thread_id: 't-b', thread_unsettled: true, apply_ready: false, thread_settling: true });
  const parked = makeChange({ id: 'c', thread_id: 't-c', thread_unsettled: true, apply_ready: false, thread_settling: false });
  const resolving = makeChange({
    id: 'd', thread_id: 't-d', thread_unsettled: true, apply_ready: false, thread_settling: true, resolving_conflict: true,
  });
  const none = new Set<string>();

  it('puts every change in exactly one section, split on whether its thread finished', () => {
    const s = pendingSections([settled, settling, parked, resolving], none);
    expect(s.ready.map((c) => c.id)).toEqual(['a']);
    expect(s.notFinished.map((c) => c.id)).toEqual(['b', 'c', 'd']);
  });

  it('keeps a finished change that still needs hardening out of Ready', () => {
    const unhardened = makeChange({ id: 'e', thread_id: 't-e', needs_hardening: true, apply_ready: false });
    const s = pendingSections([settled, unhardened], none);
    expect(s.ready.map((c) => c.id)).toEqual(['a']);
    expect(s.notFinished.map((c) => c.id)).toEqual(['e']);
  });

  it('never counts a parked thread as ready', () => {
    expect(pendingSections([parked], none).ready).toEqual([]);
  });

  it('keeps Discard All to Ready, and to more than one change there', () => {
    expect(pendingSections([settled, settling], none).showDiscardAll).toBe(false);
    const other = makeChange({ id: 'f', thread_id: 't-f' });
    expect(pendingSections([settled, other, settling], none).showDiscardAll).toBe(true);
  });

  it('offers Apply All while something is ready, or a batch still runs', () => {
    expect(pendingSections([settled], none).showApplyAll).toBe(true);
    expect(pendingSections([parked], none).showApplyAll).toBe(false);
    expect(pendingSections([parked], none, true).showApplyAll).toBe(true);
  });

  it('moves a change an apply or the lane holds to Applying, out of Ready', () => {
    const other = makeChange({ id: 'f', thread_id: 't-f' });
    const s = pendingSections([settled, other, settling], none, false, new Set(['a', 'b']));
    expect(s.applying.map((c) => c.id)).toEqual(['a', 'b']);
    expect(s.ready.map((c) => c.id)).toEqual(['f']);
    expect(s.notFinished).toEqual([]);
    expect(s.armable).toEqual([]);
  });

  it('offers no Apply All while every ready change is already applying', () => {
    const s = pendingSections([settled], none, false, new Set(['a']));
    expect(s.canApplyNow).toBe(false);
    expect(s.showApplyAll).toBe(false);
    expect(s.showDiscardAll).toBe(false);
  });

  it('arms settling and parked changes, but not resolving ones', () => {
    expect(pendingSections([settling, parked, resolving], none).armable.map((c) => c.id)).toEqual(['b', 'c']);
  });

  it('wears the cancel face only once every armable change is armed', () => {
    const other = makeChange({ id: 'g', thread_id: 't-g', thread_unsettled: true, apply_ready: false, thread_settling: true });
    expect(pendingSections([settling, other], new Set(['t-b'])).armed).toBe(false);
    expect(pendingSections([settling, other], new Set(['t-b', 't-g'])).armed).toBe(true);
  });

  it('ignores arms on threads it does not list', () => {
    expect(pendingSections([settling], new Set(['elsewhere'])).armed).toBe(false);
    expect(pendingSections([], new Set(['elsewhere'])).armed).toBe(false);
  });
});
