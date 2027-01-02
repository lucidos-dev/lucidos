import { createContext, type ComponentChildren } from 'preact';
import { createPortal } from 'preact/compat';
import { useContext, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { Reaction } from '../../api/client/reactions';
import type { ReactionSide } from '../../generated/thread-event-wire';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { currentReactionsEnabled } from '../../store/actions/preferences';
import { threadOnScreen } from '../../store/actions/seen-target';
import { Reactions, type ReactionPlace } from '../../store/reactions';
import { mergeOrder, type Entry } from '../shared/arrivals';
import { LoadableError } from '../shared/LoadableError';
import { LoadingFade } from '../shared/LoadingFade';
import { Overlay } from '../shared/Overlay';
import { SkeletonProvider, SkBlock } from '../shared/Skeleton';
import { SurfaceHead } from '../shared/Surface';
import { AddReactionIcon } from '../shared/icons';
import { ReactionChip } from './ReactionChip';
import { ReactionEmoji } from './ReactionEmoji';
import { playReactionSound, unlockReactionSoundOnFirstGesture } from '../../utils/reactionSound';
import { scaledDurationMs } from '../../utils/motion';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { lazyComponent, whenLoaded, type PendingOpen } from '../../utils/lazyComponent';
import { pageSetup } from '../../store/workspaceState';
import { runTimeout } from '../../store/workspaceRun';

const EmojiPicker = lazyComponent(() => import('./EmojiPicker').then(m => m.EmojiPicker));
pageSetup(() => prefetchWhenIdle(EmojiPicker));

const Context = createContext<Reactions | null>(null);
const LEAVE_MS = 180;
const LEAVE_SLACK_MS = 20;

export function ThreadReactions({ threadId, children }: { threadId: string; children: ComponentChildren }) {
  const enabled = currentReactionsEnabled();
  const store = useMemo(() => (enabled ? new Reactions(threadId, () => threadOnScreen(threadId)) : null), [enabled, threadId]);
  useEffect(() => {
    if (!store) return;
    const stops = [
      store.watch(),
      store.cue.subscribe(cue => { if (cue) void playReactionSound(cue.kind); }),
      unlockReactionSoundOnFirstGesture(),
    ];
    return () => stops.forEach(stop => stop());
  }, [store]);
  const state = store?.projection.value;
  return (
    <Context.Provider value={store}>
      {children}
      {state?.status === 'failed' && <LoadableError error={state.error} noun="reactions" onRetry={() => void store?.reload()} />}
    </Context.Provider>
  );
}

function ReactionDetailsModal({ anchor, close, rows, store }: {
  anchor: HTMLElement; close: () => void; rows: Reaction[]; store: Reactions;
}) {
  useEffect(() => { if (!rows.length) close(); }, [rows.length]);
  return createPortal(
    <Overlay open anchor={anchor} onClose={close} overlayClass="protected-surface"
      panelClass="surface surface-raised confirm-dialog protected-surface"
      panelRole="dialog" ariaModal panelProps={{ 'aria-label': 'Reactions' }}>
      <SurfaceHead title="Reactions" onClose={close} closeLabel="Close reactions" />
      <div class="surface-body dialog-body" tabIndex={-1}>
        {rows.map(row => (
          <div class="list-row" key={row.reaction_event_ids[0] ?? row.emoji}>
            <ReactionEmoji emoji={row.emoji} />
            <div class="list-row-info">
              <div class="list-row-title">{row.mine ? 'You' : row.label}</div>
              <div class="list-row-details">{row.created && <time dateTime={row.created}>{new Date(row.created).toLocaleString()}</time>}</div>
            </div>
            {row.mine && row.reaction_event_ids.length > 0 && (
              <div class="list-row-actions">
                <button type="button" class="action-btn action-btn-danger" onClick={() => {
                  close();
                  void store.remove(row);
                }}>Remove</button>
              </div>
            )}
          </div>
        ))}
      </div>
    </Overlay>, document.body,
  );
}

type Open = { kind: 'picker'; anchor: HTMLButtonElement } | { kind: 'details'; anchor: HTMLElement };

interface DrawnChip extends Entry<Reaction[]> { arriving: boolean; leaving: boolean }

function useDrawnChips(turnId: string, rows: Reaction[], loaded: boolean): DrawnChip[] {
  const drawn = useRef<{ turnId: string; chips: Entry<Reaction[]>[] }>({ turnId, chips: [] });
  const settled = useRef(false);
  const [, redraw] = useState(0);
  if (drawn.current.turnId !== turnId) drawn.current = { turnId, chips: [] };
  const live = [...new Set(rows.map(row => row.emoji))]
    .map(key => ({ key, item: rows.filter(row => row.emoji === key) }));
  const liveKeys = new Set(live.map(chip => chip.key));
  const chips = mergeOrder(drawn.current.chips, live);
  drawn.current.chips = chips;
  const leaving = chips.filter(chip => !liveKeys.has(chip.key)).map(chip => chip.key);
  useEffect(() => {
    settled.current = loaded;
  }, [loaded]);
  useEffect(() => {
    if (!leaving.length) return;
    const timer = runTimeout(() => {
      drawn.current.chips = drawn.current.chips.filter(chip => !leaving.includes(chip.key));
      redraw(n => n + 1);
    }, scaledDurationMs(LEAVE_MS) + LEAVE_SLACK_MS);
    return () => clearTimeout(timer);
  }, [leaving.join(' ')]);
  return chips.map(chip => ({ ...chip, arriving: settled.current, leaving: !liveKeys.has(chip.key) }));
}

interface RowProps {
  turnId: string;
  side: ReactionSide;
  replyIds?: readonly string[];
  strays?: readonly string[] | null;
  actions?: ComponentChildren;
}

export function ReactionRow({ turnId, side, replyIds = [], strays = [], actions }: RowProps) {
  const store = useContext(Context);
  const [open, setOpen] = useState<Open | null>(null);
  const pending = useRef<PendingOpen | null>(null);
  useEffect(() => () => pending.current?.cancel(), [turnId]);
  const state = store?.projection.value ?? { status: 'not-loaded' };
  const delayed = useDelayedLoading(state);
  const place: ReactionPlace = { target: { turn_event_id: turnId, side }, replyIds, strays };
  const rows = store?.at(place) ?? [];
  const chips = useDrawnChips(turnId, rows, state.status === 'loaded');
  if (!store) return actions ? <div class="reaction-row" data-side={side}>{actions}</div> : null;
  const newestReplyId = replyIds[replyIds.length - 1];
  const canAdd = side === 'message' || (newestReplyId !== undefined && newestReplyId !== turnId);
  if (!canAdd && chips.length === 0 && !actions) return null;
  const close = () => setOpen(null);
  return (
    <div class="reaction-row" data-side={side}>
      {chips.map(({ key: emoji, item: group, arriving, leaving }) => (
        <ReactionChip key={emoji} emoji={emoji} rows={group} arriving={arriving} leaving={leaving}
          pulse={store.pulseOf(place, emoji)} toggles={canAdd || group.some(row => row.mine)}
          onToggleMine={() => store.toggle(place, emoji)}
          onDetails={anchor => setOpen({ kind: 'details', anchor })} />
      ))}
      {actions}
      {canAdd && <LoadingFade showSkeleton={delayed} skeleton={<SkeletonProvider><SkBlock circle w="1rem" h="1rem" /></SkeletonProvider>}>
        <button type="button" class="icon-btn inline-icon reaction-add" aria-label="Add reaction" data-tooltip="Add reaction"
          aria-haspopup="dialog" aria-expanded={open?.kind === 'picker'} disabled={state.status !== 'loaded'}
          onClick={e => {
            const anchor = e.currentTarget;
            pending.current?.cancel();
            if (open) return close();
            pending.current = whenLoaded(EmojiPicker, () => {
              if (anchor.isConnected) setOpen({ kind: 'picker', anchor });
            }, anchor);
          }}><AddReactionIcon /></button>
      </LoadingFade>}
      {canAdd && open?.kind === 'picker' && <EmojiPicker anchor={open.anchor} close={close} choose={emoji => store.add(place, emoji)} />}
      {open?.kind === 'details' && <ReactionDetailsModal anchor={open.anchor} close={close} rows={rows} store={store} />}
    </div>
  );
}
