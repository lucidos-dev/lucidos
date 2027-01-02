import type { ComponentChildren } from 'preact';
import type { AgentMessage } from '../../store/types';
import { copyToClipboard } from '../../utils/clipboard';
import { trimKeepingIndent } from './copyLastResponse';
import { CopyTextButton } from './CopyTextButton';
import { ReactionRow } from './ReactionRow';

export function AgentMessageRow({ turnId, message, strays, children }: {
  turnId: string;
  message: AgentMessage;
  strays: readonly string[] | null;
  children: ComponentChildren;
}) {
  return (
    <div class="response-message">
      {children}
      <div class="response-message-controls">
        <ReactionRow turnId={turnId} side="reply" replyIds={message.ids} strays={strays}
          actions={<CopyTextButton label="Copy message"
            onCopy={() => void copyToClipboard(trimKeepingIndent(message.md), 'Message copied')} />} />
      </div>
    </div>
  );
}
