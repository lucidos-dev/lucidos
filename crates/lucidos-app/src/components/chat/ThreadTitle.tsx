import { ThreadStatusIcon } from '../shared/ThreadStatusIcon';
import { ThreadIcon } from '../shared/ThreadIcon';
import { CodingAgentPill } from '../shared/CodingAgentPill';
import type { VisualStatus } from '../shared/threadVisualStatus';
import { PinThreadButton } from '../shared/PinThreadButton';
import { threadIsPinnable } from '../../store/actions/threadActions';
import { ThreadOverflowMenu } from '../shared/ThreadOverflowMenu';
import { revealThreadInFolders } from '../drawer/ThreadDrawer';
import { isElementVisible } from '../../utils/elementVisibility';
import { openFind } from '../../store/actions/find-bar';
import { threadMap } from '../../store/store';
import { resolveCodingAgent } from '../../store/composeSelections';
import { effectiveCodingAgentBackend } from './promptToggleMode';
import type { ThreadState } from '../../store/thread-events';

export function ThreadHarnessBadge({ threadId, ariaHidden }: {
  threadId: string;
  ariaHidden?: boolean;
}) {
  const thread = threadMap.value.get(threadId);
  if (!thread) return null;
  const agent = effectiveCodingAgentBackend(thread, resolveCodingAgent(threadId));
  if (!agent) return null;
  return <CodingAgentPill agent={agent} class="thread-harness-badge" ariaHidden={ariaHidden} />;
}

export function ThreadTitlePin({ thread }: { thread: ThreadState }) {
  const { id, saved } = thread.meta;
  if (!threadIsPinnable(thread.meta)) return null;
  return (
    <span class="thread-view-header-actions">
      <PinThreadButton threadId={id} saved={saved} />
    </span>
  );
}

export function ThreadTitleMenu({ thread, title, status, trailingSpacer }: {
  thread: ThreadState;
  title: string;
  status: VisualStatus | null;
  trailingSpacer?: boolean;
}) {
  const { id, state, home } = thread.meta;
  const listed = state !== 'composing' && !home;

  return (
    <ThreadOverflowMenu threadId={id} title={title}
      onShowInFolders={listed ? () => revealThreadInFolders(id) : undefined}
      onFindInThread={state !== 'composing' ? () => openFind('thread') : undefined}
      face={{
        class: 'thread-title thread-title-menu',
        children: (
          <span class="thread-title-text">
            <span class="thread-status-line"><ThreadStatusIcon status={status} /></span>
            <span class="thread-title-label">
              <ThreadIcon home={home === true} />
              {title}
              {trailingSpacer && (
                <>
                  {' '}
                  <span class="thread-title-trailing-spacer" aria-hidden="true" />
                </>
              )}
            </span>
          </span>
        ),
      }} />
  );
}

export function openThreadTitleMenu(): void {
  for (const button of document.querySelectorAll<HTMLElement>('.thread-title-menu')) {
    if (isElementVisible(button)) {
      button.click();
      return;
    }
  }
}
