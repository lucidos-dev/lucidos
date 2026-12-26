import { useEffect, useRef } from 'preact/hooks';
import type { ThreadHoldSummary } from '../../api/threads';
import type { ThreadState } from '../../store/thread-events';
import { focusedThreadId, setAsideChangeForThread, setAsideChanges, showToast, threadMap } from '../../store/store';
import { ensureChangesHistoryLoaded } from '../../store/actions/chat-changes';
import { resumeHeldThread } from '../../store/actions/threadHold';
import { focusThread } from '../../store/actions/threads';
import { countWords, formatNotificationDate } from '../../utils/formatTime';
import { Disclosure } from '../shared/Disclosure';
import { HoldIcon } from '../shared/icons';

export function holdPlacer(hold: ThreadHoldSummary, threads: ReadonlyMap<string, ThreadState>): string {
  const by = hold.placed_by;
  if (by?.kind === 'device') return 'You';
  if (by?.kind === 'api' && by.source_thread_id) {
    const title = threads.get(by.source_thread_id)?.meta.title;
    return title ? `The agent of ${title}` : 'An agent';
  }
  return 'Lucidos';
}

export function holdWaiting(
  rootId: string,
  threads: ReadonlyMap<string, ThreadState>,
  hasSetAsideChange?: (threadId: string) => boolean,
): string {
  let subThreads = 0;
  let changes = hasSetAsideChange?.(rootId) ? 1 : 0;
  for (const thread of threads.values()) {
    if (thread.meta.id === rootId || thread.meta.hold?.root_thread_id !== rootId) continue;
    subThreads += 1;
    if (hasSetAsideChange?.(thread.meta.id)) changes += 1;
  }
  const parts = [
    subThreads > 0 ? countWords(subThreads, 'sub-thread') : null,
    changes > 0 ? countWords(changes, 'change') : null,
  ].filter((part): part is string => part !== null);
  const unknown = 'Set-aside change counts are unavailable.';
  if (parts.length === 0) return hasSetAsideChange ? 'Nothing else waits with it.' : unknown;
  const verb = subThreads + changes === 1 ? 'waits' : 'wait';
  const known = `${parts.join(' and ')} ${verb} with it.`;
  return hasSetAsideChange ? known : `${known} ${unknown}`;
}

type Shown = {
  threadId: string;
  label: string;
  hint: string;
  detail: string;
  rootId: string | null;
  rootTitle: string;
};

function shownFor(thread: ThreadState, hold: ThreadHoldSummary): Shown {
  const threads = threadMap.value;
  const isRoot = hold.root_thread_id === thread.meta.id;
  const rootTitle = threads.get(hold.root_thread_id)?.meta.title || 'the thread it was placed on';
  const who = holdPlacer(hold, threads);
  const when = formatNotificationDate(new Date(hold.placed_at));
  const reach = isRoot
    ? holdWaiting(thread.meta.id, threads, setAsideChanges.value.status === 'loaded'
      ? (id) => !!setAsideChangeForThread(id) : undefined)
    : `It came with the hold on ${rootTitle}, and Resume lives there.`;
  return {
    threadId: thread.meta.id,
    label: `On hold: ${hold.reason}`,
    hint: ` · ${who}, ${when}`,
    detail:
      `${who} put this thread on hold (${when}): “${hold.reason}”. Only messages wake it until someone resumes it. Finished sub-threads, background tasks, triggers and applied changes won't. ${reach} A message gets its answer, and the thread stays on hold.`,
    rootId: isRoot ? null : hold.root_thread_id,
    rootTitle,
  };
}

export function HoldStrip() {
  const threadId = focusedThreadId.value;
  const thread = threadId ? threadMap.value.get(threadId) : undefined;
  const hold = thread?.meta.hold ?? null;
  const heldThreadId = hold ? threadId : null;
  useEffect(() => {
    if (heldThreadId) ensureChangesHistoryLoaded();
  }, [heldThreadId]);
  const shown = useRef<Shown | null>(null);
  if (thread && hold) shown.current = shownFor(thread, hold);
  const last = shown.current;
  return (
    <Disclosure open={!!hold}>
      {last && (
        <div class="hold-strip" data-role="hold-strip">
          <button
            class="hold-strip-reason"
            onClick={() => showToast(last.detail, 'info', { title: 'On hold' })}
          >
            <HoldIcon />
            <span class="hold-strip-text">
              <span class="hold-strip-label">{last.label}</span>
              <span class="hold-strip-hint">{last.hint}</span>
            </span>
          </button>
          {last.rootId === null ? (
            <button class="action-btn protected-surface" onClick={() => void resumeHeldThread(last.threadId)}>
              Resume
            </button>
          ) : (
            <button
              class="action-btn action-btn-secondary protected-surface"
              data-tooltip={`Resume lives on ${last.rootTitle}`}
              onClick={() => focusThread(last.rootId!)}
            >
              Open {last.rootTitle}
            </button>
          )}
        </div>
      )}
    </Disclosure>
  );
}
