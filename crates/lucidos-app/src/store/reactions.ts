import { onRunEnd, runTimeout, whileRun } from './workspaceRun';
import { workspaceOwned, workspaceSet } from './workspaceState';
import { signal } from '@preact/signals';
import { getReactions, postReaction, type Reaction, type ReactionChange } from '../api/client/reactions';
import type { ReactionTarget } from '../generated/thread-event-wire';
import { isReducedMotion, scaledDurationMs } from '../utils/motion';
import { generateUuid } from '../utils/uuid';
import { gapRefreshedVersion } from './eventGap';
import { showToast } from './store';
import { loadingIfFresh, toFailed, type Loadable } from './types';

const version = workspaceOwned(gapRefreshedVersion());
const watched = workspaceSet<Reactions>();

export type ReactionCue = 'own' | 'arrival' | 'removed';

const PULSE_MS = 700;
const PULSE_SLACK_MS = 50;

export function refreshReactions(threadId?: string, addedEventId?: string) {
  if (!threadId) version.value++;
  else for (const store of watched) if (store.threadId === threadId) void store.reload(addedEventId);
}

export interface ReactionPlace {
  target: ReactionTarget;
  replyIds: readonly string[];
  strays: readonly string[] | null;
}

type Placed = Pick<Reaction, 'target' | 'reply_event_id'>;

function holds({ target, replyIds, strays }: ReactionPlace, placed: Placed) {
  if (placed.target.side !== target.side) return false;
  const named = placed.reply_event_id;
  if (strays === null) return named !== undefined && replyIds.includes(named);
  if (named !== undefined) return replyIds.includes(named) || strays.includes(named);
  return placed.target.turn_event_id === target.turn_event_id;
}

const UNSAVED_REACTOR = -1;

function onePerReactor(rows: Reaction[]): Reaction[] {
  const merged = new Map<string, Reaction>();
  for (const row of rows) {
    const key = `${row.reactor}:${row.emoji}`;
    const first = merged.get(key);
    merged.set(key, first
      ? { ...first, reaction_event_ids: [...first.reaction_event_ids, ...row.reaction_event_ids] }
      : row);
  }
  return [...merged.values()];
}

interface Pulse extends Placed {
  id: number;
  emoji: string;
}

export class Reactions {
  readonly projection = signal<Loadable<Reaction[]>>({ status: 'not-loaded' });
  readonly cue = signal<{ kind: ReactionCue } | null>(null);
  private readonly pending = signal<ReactionChange[]>([]);
  private readonly pulses = signal<readonly Pulse[]>([]);
  private readonly added = new Set<string>();
  private generation = 0;
  private pulseCount = 0;
  private latestLoad: Promise<void> = Promise.resolve();

  constructor(readonly threadId: string, private readonly onScreen: () => boolean) {}

  watch() {
    watched.add(this);
    const unsubscribe = version.subscribe(whileRun(() => { void this.reload(); }));
    const stop = () => {
      watched.delete(this);
      unsubscribe();
    };
    const unregister = onRunEnd(stop);
    return () => { unregister(); stop(); };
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
    for (const row of arrivals) this.pulse(row, row.emoji);
    this.cue.value = { kind: 'arrival' };
  }

  private pulse({ target, reply_event_id }: Placed, emoji: string) {
    if (isReducedMotion()) return;
    const id = ++this.pulseCount;
    this.pulses.value = [...this.pulses.peek(), { target, reply_event_id, emoji, id }];
    runTimeout(() => {
      this.pulses.value = this.pulses.peek().filter(pulse => pulse.id !== id);
    }, scaledDurationMs(PULSE_MS) + PULSE_SLACK_MS);
  }

  pulseOf(place: ReactionPlace, emoji: string): number | undefined {
    return this.pulses.value.filter(pulse => pulse.emoji === emoji && holds(place, pulse)).pop()?.id;
  }

  at(place: ReactionPlace): Reaction[] {
    const state = this.projection.value;
    if (state.status !== 'loaded') return [];
    let rows = state.data.filter(row => holds(place, row));
    for (const change of this.pending.value) {
      if ('reaction_event_ids' in change) {
        rows = rows.filter(row => !row.reaction_event_ids.some(id => change.reaction_event_ids.includes(id)));
      } else if (holds(place, change) && !rows.some(r => r.mine && r.emoji === change.emoji)) {
        const { target, reply_event_id, emoji } = change;
        rows.push({ target, reply_event_id, emoji, reactor: UNSAVED_REACTOR, mine: true, label: 'You', created: '', reaction_event_ids: [] });
      }
    }
    return onePerReactor(rows);
  }

  private own(place: ReactionPlace, emoji: string) {
    return this.at(place).find(row => row.mine && row.emoji === emoji);
  }

  private isSaving(place: ReactionPlace, emoji: string): boolean {
    const state = this.projection.peek();
    const stored = state.status === 'loaded' ? state.data : [];
    return this.pending.peek().some(change => ('reaction_event_ids' in change
      ? stored.some(row => holds(place, row) && row.emoji === emoji
        && row.reaction_event_ids.some(id => change.reaction_event_ids.includes(id)))
      : holds(place, change) && change.emoji === emoji));
  }

  toggle(place: ReactionPlace, emoji: string) {
    if (this.isSaving(place, emoji)) return;
    const own = this.own(place, emoji);
    if (own) void this.remove(own);
    else void this.add(place, emoji);
  }

  async add(place: ReactionPlace, emoji: string) {
    if (this.own(place, emoji)) return true;
    const placed = { target: place.target, reply_event_id: place.replyIds[place.replyIds.length - 1] };
    this.pulse(placed, emoji);
    this.cue.value = { kind: 'own' };
    return this.save({ ...placed, emoji, request_id: generateUuid() });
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
