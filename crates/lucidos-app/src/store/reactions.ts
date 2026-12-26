import { signal } from '@preact/signals';
import { getReactions, postReaction, type Reaction, type ReactionChange } from '../api/client/reactions';
import type { ReactionTarget } from '../generated/thread-event-wire';
import { generateUuid } from '../utils/uuid';
import { gapRefreshedVersion } from './eventGap';
import { showToast } from './store';
import { loadingIfFresh, toFailed, type Loadable } from './types';

const version = gapRefreshedVersion();
const watched = new Set<Reactions>();

export function refreshReactions(threadId?: string) {
  if (!threadId) version.value++;
  else for (const store of watched) if (store.threadId === threadId) void store.reload();
}

function sameTarget(a: ReactionTarget, b: ReactionTarget) {
  return a.turn_event_id === b.turn_event_id && a.side === b.side;
}

export class Reactions {
  readonly projection = signal<Loadable<Reaction[]>>({ status: 'not-loaded' });
  private readonly pending = signal<ReactionChange[]>([]);
  private generation = 0;

  constructor(readonly threadId: string) {}

  watch() {
    watched.add(this);
    const unsubscribe = version.subscribe(() => { void this.reload(); });
    return () => {
      watched.delete(this);
      unsubscribe();
    };
  }

  async reload() {
    const generation = ++this.generation;
    this.projection.value = loadingIfFresh(this.projection.peek());
    try {
      const data = await getReactions(this.threadId);
      if (generation === this.generation) this.projection.value = { status: 'loaded', data };
    } catch (error) {
      if (generation === this.generation) this.projection.value = toFailed(error);
    }
  }

  forTarget(target: ReactionTarget): Reaction[] {
    const state = this.projection.value;
    if (state.status !== 'loaded') return [];
    let rows = state.data.filter(row => sameTarget(row.target, target));
    for (const change of this.pending.value) {
      if ('reaction_event_ids' in change) {
        rows = rows.filter(row => !row.reaction_event_ids.some(id => change.reaction_event_ids.includes(id)));
      } else if (sameTarget(change.target, target) && !rows.some(r => r.mine && r.emoji === change.emoji)) {
        rows.push({ target, emoji: change.emoji, mine: true, label: 'You', created: '', reaction_event_ids: [] });
      }
    }
    return rows;
  }

  add(target: ReactionTarget, emoji: string) {
    return this.save({ target, emoji, request_id: generateUuid() });
  }

  remove(row: Reaction) {
    return this.save({ reaction_event_ids: row.reaction_event_ids });
  }

  private async save(change: ReactionChange) {
    this.pending.value = [...this.pending.peek(), change];
    try {
      await postReaction(this.threadId, change);
      await this.reload();
      return true;
    } catch {
      const verb = 'emoji' in change ? 'add' : 'remove';
      showToast(`Couldn't ${verb} the reaction. Try again.`, 'error');
      return false;
    } finally {
      this.pending.value = this.pending.peek().filter(item => item !== change);
    }
  }
}
