import { confirmWorkspaceRelocation, reviewWorkspaceRelocation } from '../../api/client/control';
import { showConfirm } from '../../store/store';

export async function reviewWorkspaceMove(id: string): Promise<boolean> {
  const review = await reviewWorkspaceRelocation(id);
  const affected = review.threads.length;
  if (review.blocker && (!review.confirmation || affected === 0)) {
    throw new Error(review.blocker);
  }
  const preserve = 'Your Lucidos conversations, worktrees, pending changes, and original Claude Code files stay intact.';
  const approved = review.confirmation
    ? await showConfirm(
      `Lucidos couldn’t verify the Claude Code history for ${affected} ${affected === 1 ? 'thread' : 'threads'}. ${affected === 1 ? 'Its next Claude Code session will start fresh.' : 'Their next Claude Code sessions will start fresh.'}\n\n${preserve}`,
      'Move workspace',
      {
        title: 'Move workspace without Claude Code resume?',
        variant: 'danger',
        details: {
          groups: [{
            header: 'Threads that will start fresh',
            items: review.threads.map((thread) => thread.title || `Untitled thread (${thread.thread_id.slice(0, 8)})`),
          }],
        },
      },
    )
    : await showConfirm(
      'Lucidos verified Claude Code resume. Your workspace address will stay the same.',
      'Move workspace',
      { title: 'Move workspace?', variant: 'default' },
    );
  if (!approved) return false;
  await confirmWorkspaceRelocation(id, review.confirmation);
  return true;
}
