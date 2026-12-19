import type { Notification } from '../types';
import { threadMap, workspaceName } from '../store';
import { sendSeededPrompt } from './compose';
import { REMOTE_GATEWAY } from '../../utils/basePath';
import { formatNotificationDate } from '../../utils/formatTime';
import { quoteBlock } from '../../utils/markdownQuote';
import { linkedWorkspaceRef } from '../../utils/threadLinkWorkspace';

function linkedThreadId(n: Notification): string | null {
  if (n.thread_id) return n.thread_id;
  if (n.tap?.kind === 'navigate' && n.tap.to.target === 'thread') {
    return n.tap.to.id ?? null;
  }
  return null;
}

function linkedThreadMarkdown(threadId: string): string {
  const title = threadMap.value.get(threadId)?.meta.title?.trim() || 'Linked thread';
  const safeTitle = title.replace(/[\[\]]/g, '');
  const ws = workspaceName.value
    ? `${linkedWorkspaceRef(workspaceName.value, REMOTE_GATEWAY)}/`
    : '';
  return `[${safeTitle}](thread:${ws}${threadId})`;
}

export function notificationDiscussPrompt(n: Notification): string {
  const when = formatNotificationDate(new Date(n.created_at));
  const title = n.title.trim() || 'Notification';
  const body = n.message.trim();
  const block = body ? `**${title}**\n\n${body}` : `**${title}**`;
  const threadId = linkedThreadId(n);
  const threadLine = threadId ? `\n\nLinked thread: ${linkedThreadMarkdown(threadId)}` : '';
  return `Let's discuss this notification (${when}):\n\n${quoteBlock(block)}${threadLine}`;
}

export async function discussNotification(n: Notification): Promise<void> {
  await sendSeededPrompt(
    notificationDiscussPrompt(n),
    'start a discussion about this notification',
  );
}
