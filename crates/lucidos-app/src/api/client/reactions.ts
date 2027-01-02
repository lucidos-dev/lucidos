import type { ReactionTarget } from '../../generated/thread-event-wire';
import { API, json, mutatingFetchIdempotent, throwIfNotOk } from './_core';

export interface Reaction {
  reaction_event_ids: string[];
  target: ReactionTarget;
  reply_event_id?: string;
  emoji: string;
  reactor: number;
  label: string;
  mine: boolean;
  created: string;
}

function endpoint(threadId: string) {
  return `${API}/threads/${encodeURIComponent(threadId)}/reactions`;
}

export async function getReactions(threadId: string): Promise<Reaction[]> {
  const result = await json<{ reactions: Reaction[] }>(endpoint(threadId));
  return result.reactions;
}

export type ReactionChange = { target: ReactionTarget; emoji: string; request_id: string; reply_event_id?: string } | { reaction_event_ids: string[] };

export async function postReaction(threadId: string, change: ReactionChange): Promise<void> {
  const url = endpoint(threadId) + ('reaction_event_ids' in change ? '/remove' : '');
  const response = await mutatingFetchIdempotent(url, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(change),
  });
  await throwIfNotOk(response);
}
