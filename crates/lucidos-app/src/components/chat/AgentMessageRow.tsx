import type { ComponentChildren } from 'preact';
import { useLayoutEffect, useRef } from 'preact/hooks';
import type { AgentMessage } from '../../store/types';
import { copyToClipboard } from '../../utils/clipboard';
import { trimKeepingIndent } from './copyLastResponse';
import { CopyTextButton } from './CopyTextButton';
import { ReactionRow } from './ReactionRow';

const controlsObserver = new ResizeObserver(entries => {
  for (const { target, borderBoxSize: [box] } of entries) {
    const { style } = target.parentElement as HTMLElement;
    style.setProperty('--message-controls-width', `${Math.ceil(box.inlineSize)}px`);
    style.setProperty('--message-controls-height', `${Math.ceil(box.blockSize)}px`);
  }
});

export function AgentMessageRow({ turnId, message, strays, children }: {
  turnId: string;
  message: AgentMessage;
  strays: readonly string[] | null;
  children: ComponentChildren;
}) {
  const controls = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = controls.current;
    if (!el) return undefined;
    controlsObserver.observe(el);
    return () => controlsObserver.unobserve(el);
  }, []);
  return (
    <div class="response-message">
      {children}
      <div class="response-message-controls" ref={controls}>
        <ReactionRow turnId={turnId} side="reply" replyIds={message.ids} strays={strays}
          actions={<CopyTextButton label="Copy message"
            onCopy={() => void copyToClipboard(trimKeepingIndent(message.md), 'Message copied')} />} />
      </div>
    </div>
  );
}
