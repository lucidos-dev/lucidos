import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { ComponentChildren, VNode } from 'preact';

vi.mock('../../../store/actions/threads', () => ({
  focusThreadOrBootstrap: vi.fn(),
}));

import { ChildMovedOutRow, ChildStoppedRow } from '../ChildCompletionRow';
import { STOPPED_CHILD_ANSWER_CARD, STOPPED_CHILD_CONTINUE, STOPPED_CHILD_SETTLE, StoppedChildNotice } from '../StoppedChildNotice';
import { focusThreadOrBootstrap } from '../../../store/actions/threads';
import { threadMap } from '../../../store/store';
import { makeThread } from '../../../store/__tests__/thread-flows-helpers';
import type { ThreadMeta } from '../../../store/thread-events';
import type { ThreadStatus } from '../../../generated/thread-lifecycle';

interface AnyVNode extends VNode<{ children?: ComponentChildren; class?: string; [k: string]: unknown }> {}

function vnodeText(n: ComponentChildren): string {
  if (n === null || n === undefined || typeof n === 'boolean') return '';
  if (typeof n === 'string' || typeof n === 'number') return String(n);
  if (Array.isArray(n)) return n.map(vnodeText).join('');
  return vnodeText((n as AnyVNode).props.children);
}

function findByClass(node: ComponentChildren, cls: string): AnyVNode | null {
  if (node === null || node === undefined || typeof node === 'boolean') return null;
  if (typeof node === 'string' || typeof node === 'number') return null;
  if (Array.isArray(node)) {
    for (const c of node) {
      const m = findByClass(c, cls);
      if (m) return m;
    }
    return null;
  }
  const v = node as AnyVNode;
  const klass = (v.props?.class as string | undefined) ?? '';
  if (typeof klass === 'string' && klass.split(/\s+/).includes(cls)) return v;
  return findByClass(v.props?.children, cls);
}

function meta(overrides: Partial<ThreadMeta>): ThreadMeta {
  return {
    parentThreadId: 'parent-uuid',
    parentThreadTitle: 'Work the ticket',
    isStoppedChild: true,
    ...overrides,
  } as ThreadMeta;
}

beforeEach(() => {
  vi.clearAllMocks();
});

describe('ChildStoppedRow', () => {
  function loadChild(isStoppedChild: boolean, status: ThreadStatus = 'idle') {
    const { map } = makeThread('child-uuid');
    const child = map.get('child-uuid')!;
    child.meta = { ...child.meta, isStoppedChild, status };
    threadMap.value = map;
  }

  function stateLabel(): string {
    const tree = ChildStoppedRow({ childThreadId: 'child-uuid', childThreadTitle: 'Fix the ticket' });
    return vnodeText(findByClass(tree, 'event-row-state'));
  }

  beforeEach(() => {
    threadMap.value = new Map();
  });

  it('says the child stopped and waits for the user, with a link to it', () => {
    loadChild(true);
    const tree = ChildStoppedRow({ childThreadId: 'child-uuid', childThreadTitle: 'Fix the ticket' });
    const row = findByClass(tree, 'event-row');
    expect(row!.props['data-state']).toBe('stopped');
    expect(vnodeText(findByClass(tree, 'event-row-subject'))).toBe('Child thread stopped');
    expect(vnodeText(row)).toContain('Fix the ticket');
    expect(vnodeText(findByClass(tree, 'event-row-state'))).toBe('Waiting for you');
    expect(findByClass(tree, 'event-row-state')!.props['data-tone']).toBe('live');

    const link = findByClass(tree, 'accent-link')!;
    (link.props as unknown as { onClick: () => void }).onClick();
    expect(focusThreadOrBootstrap).toHaveBeenCalledWith('child-uuid');
  });

  it('stops claiming the child waits once the child continues', () => {
    loadChild(false);
    expect(stateLabel()).toBe('No longer waiting');
  });

  it('says on hold rather than waiting for you when a stopped child is held', () => {
    loadChild(true);
    const child = threadMap.value.get('child-uuid')!;
    child.meta = {
      ...child.meta,
      hold: { reason: 'Paused', root_thread_id: 'child-uuid', placed_at: '2026-04-12T00:00:00Z' },
    };
    const tree = ChildStoppedRow({ childThreadId: 'child-uuid', childThreadTitle: 'Fix the ticket' });
    expect(vnodeText(findByClass(tree, 'event-row-state'))).toBe('On hold');
    expect(findByClass(tree, 'event-row-state')!.props['data-tone']).toBe('none');
  });

  it.each<ThreadStatus>(['running', 'waiting_for_user_answer'])(
    'says the child continued while its new turn is %s',
    (status) => {
      loadChild(false, status);
      const tree = ChildStoppedRow({ childThreadId: 'child-uuid', childThreadTitle: 'Fix the ticket' });
      expect(vnodeText(findByClass(tree, 'event-row-state'))).toBe('Continued');
      expect(findByClass(tree, 'event-row-state')!.props['data-tone']).toBe('live');
    },
  );

  it('says only that the child stopped when the child is not loaded', () => {
    expect(stateLabel()).toBe('Stopped');
  });
});

describe('ChildMovedOutRow', () => {
  it('says the child moved to top level and the parent no longer waits, with a link to it', () => {
    const tree = ChildMovedOutRow({ childThreadId: 'child-uuid', childThreadTitle: 'Write the notes' });
    const row = findByClass(tree, 'event-row');
    expect(row!.props['data-state']).toBe('moved-out');
    expect(vnodeText(findByClass(tree, 'event-row-subject'))).toBe('Child thread moved to top level');
    expect(vnodeText(row)).toContain('Write the notes');
    expect(vnodeText(findByClass(tree, 'event-row-state'))).toBe('No longer waiting');

    const link = findByClass(tree, 'accent-link')!;
    (link.props as unknown as { onClick: () => void }).onClick();
    expect(focusThreadOrBootstrap).toHaveBeenCalledWith('child-uuid');
  });
});

describe('StoppedChildNotice', () => {
  it('names the waiting parent and both ways forward', () => {
    const tree = StoppedChildNotice({ meta: meta({}) });
    const text = vnodeText(tree);
    expect(text).toContain('Work the ticket');
    expect(text).toContain(STOPPED_CHILD_CONTINUE);
    expect(text).toContain(STOPPED_CHILD_SETTLE);

    const link = findByClass(tree, 'accent-link')!;
    (link.props as unknown as { onClick: () => void }).onClick();
    expect(focusThreadOrBootstrap).toHaveBeenCalledWith('parent-uuid');
  });

  it('directs the user to the open card instead of a new message', () => {
    const tree = StoppedChildNotice({ meta: meta({ status: 'waiting_for_user_answer' }) });
    const text = vnodeText(tree);
    expect(text).toContain(STOPPED_CHILD_ANSWER_CARD);
    expect(text).not.toContain(STOPPED_CHILD_CONTINUE);
    expect(text).toContain(STOPPED_CHILD_SETTLE);
  });

  it.each([
    ['a continued child', meta({ isStoppedChild: false })],
    ['a top-thread', meta({ parentThreadId: undefined })],
  ])('renders nothing for %s', (_label, m) => {
    expect(StoppedChildNotice({ meta: m })).toBeNull();
  });
});
