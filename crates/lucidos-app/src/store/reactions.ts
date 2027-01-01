import { signal } from '@preact/signals';
import { getReactions, postReaction, type Reaction, type ReactionChange } from '../api/client/reactions';
import type { ReactionTarget } from '../generated/thread-event-wire';
import { isReducedMotion, scaledDurationMs } from '../utils/motion';
import { generateUuid } from '../utils/uuid';
import { gapRefreshedVersion } from './eventGap';
import { showToast } from './store';
import { loadingIfFresh, toFailed, type Loadable } from './types';

const version = gapRefreshedVersion();
const watched = new Set<Reactions>();

export type ReactionCue = 'own' | 'arrival' | 'removed';

const PULSE_MS = 700;
const PULSE_SLACK_MS = 50;

export function refreshReactions(threadId?: string, addedEventId?: string) {
  if (!threadId) version.value++;
  else for (const store of watched) if (store.threadId === threadId) void store.reload(addedEventId);
}

function sameTarget(a: ReactionTarget, b: ReactionTarget) {
  return a.turn_event_id === b.turn_event_id && a.side === b.side;
}

function pulseKey(target: ReactionTarget, emoji: string) {
  return `${target.side}:${target.turn_event_id}:${emoji}`;
}

export class Reactions {
  readonly projection = signal<Loadable<Reaction[]>>({ status: 'not-loaded' });
  readonly cue = signal<{ kind: ReactionCue } | null>(null);
  private readonly pending = signal<ReactionChange[]>([]);
  private readonly pulses = signal<ReadonlyMap<string, number>>(new Map());
  private readonly added = new Set<string>();
  private generation = 0;
  private pulseCount = 0;
  private latestLoad: Promise<void> = Promise.resolve();

  constructor(readonly threadId: string, private readonly onScreen: () => boolean) {}

  watch() {
    watched.add(this);
    const unsubscribe = version.subscribe(() => { void this.reload(); });
    return () => {
      watched.delete(this);
      unsubscribe();
    };
  }

  reload(addedEventId?: string): Promise<void> {
    if (addedEventId && this.onScreen()) this.added.add(addedEventId);
    this.latestLoad = this.load();
    return this.latestLoad;
  }

  private async load(): Promise<void> {
    const generation = ++this.generation;
    this.projection.value = loadingIfFresh(this.projection.peek());
    try {
      const data = await getReactions(this.threadId);
      if (generation !== this.generation) return this.latestLoad;
      const previous = this.projection.peek();
      this.projection.value = { status: 'loaded', data };
      if (previous.status === 'loaded') this.announceArrivals(previous.data, data);
    } catch (error) {
      if (generation !== this.generation) return this.latestLoad;
      this.projection.value = toFailed(error);
    }
    this.added.clear();
  }

  private announceArrivals(before: Reaction[], after: Reaction[]) {
    const known = new Set(before.flatMap(row => row.reaction_event_ids).filter(id => !this.added.has(id)));
    const arrivals = after.filter(row => !row.mine
      && row.reaction_event_ids.some(id => this.added.has(id))
      && !row.reaction_event_ids.some(id => known.has(id)));
    if (!arrivals.length || !this.onScreen()) return;
    for (const row of arrivals) this.pulse(row.target, row.emoji);
    this.cue.value = { kind: 'arrival' };
  }

  private pulse(target: ReactionTarget, emoji: string) {
    if (isReducedMotion()) return;
    const key = pulseKey(target, emoji);
    const id = ++this.pulseCount;
    this.pulses.value = new Map(this.pulses.peek()).set(key, id);
    setTimeout(() => {
      if (this.pulses.peek().get(key) !== id) return;
      const rest = new Map(this.pulses.peek());
      rest.delete(key);
      this.pulses.value = rest;
    }, scaledDurationMs(PULSE_MS) + PULSE_SLACK_MS);
  }

  pulseOf(target: ReactionTarget, emoji: string): number | undefined {
    return this.pulses.value.get(pulseKey(target, emoji));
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

  private own(target: ReactionTarget, emoji: string) {
    return this.forTarget(target).find(row => row.mine && row.emoji === emoji);
  }

  private isSaving(target: ReactionTarget, emoji: string): boolean {
    const state = this.projection.peek();
    const stored = state.status === 'loaded' ? state.data : [];
    return this.pending.peek().some(change => ('reaction_event_ids' in change
      ? stored.some(row => sameTarget(row.target, target) && row.emoji === emoji
        && row.reaction_event_ids.some(id => change.reaction_event_ids.includes(id)))
      : sameTarget(change.target, target) && change.emoji === emoji));
  }

  toggle(target: ReactionTarget, emoji: string, replyEventId?: string) {
    if (this.isSaving(target, emoji)) return;
    const own = this.own(target, emoji);
    if (own) void this.remove(own);
    else void this.add(target, emoji, replyEventId);
  }

  async add(target: ReactionTarget, emoji: string, replyEventId?: string) {
    if (this.own(target, emoji)) return true;
    this.pulse(target, emoji);
    this.cue.value = { kind: 'own' };
    return this.save({ target, emoji, request_id: generateUuid(), reply_event_id: replyEventId });
  }

  remove(row: Reaction) {
    this.cue.value = { kind: 'removed' };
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
