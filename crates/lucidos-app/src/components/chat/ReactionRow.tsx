import { createContext, type ComponentChildren } from 'preact';
import { createPortal } from 'preact/compat';
import { useContext, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { Reaction } from '../../api/client/reactions';
import type { ReactionSide } from '../../generated/thread-event-wire';
import { useDelayedLoading } from '../../hooks/useDelayedLoading';
import { Reactions } from '../../store/reactions';
import { ArrivalList } from '../shared/ArrivalList';
import { LoadableError } from '../shared/LoadableError';
import { LoadingFade } from '../shared/LoadingFade';
import { Overlay } from '../shared/Overlay';
import { SkeletonProvider, SkBlock } from '../shared/Skeleton';
import { SurfaceHead } from '../shared/Surface';
import { prefetchWhenIdle } from '../../utils/idlePrefetch';
import { lazyComponent, whenLoaded, type PendingOpen } from '../../utils/lazyComponent';

const EmojiPicker = lazyComponent(() => import('./EmojiPicker').then(m => m.EmojiPicker));
prefetchWhenIdle(EmojiPicker);

const Context = createContext<Reactions | null>(null);
const unmarked = new Set<string>();

export function ThreadReactions({ threadId, children }: { threadId: string; children: ComponentChildren }) {
  const store = useMemo(() => new Reactions(threadId), [threadId]);
  useEffect(() => store.watch(), [store]);
  const state = store.projection.value;
  return (
    <Context.Provider value={store}>
      {children}
      {state.status === 'failed' && <LoadableError error={state.error} noun="reactions" onRetry={() => void store.reload()} />}
    </Context.Provider>
  );
}

function ReactionDetailsModal({ anchor, close, rows, store }: {
  anchor: HTMLButtonElement; close: () => void; rows: Reaction[]; store: Reactions;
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
            <span>{row.emoji}</span>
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

type Open = { kind: 'picker' | 'details'; anchor: HTMLButtonElement };

export function ReactionRow({ turnId, side }: { turnId: string; side: ReactionSide }) {
  const store = useContext(Context);
  const [open, setOpen] = useState<Open | null>(null);
  const pending = useRef<PendingOpen | null>(null);
  useEffect(() => () => pending.current?.cancel(), [turnId]);
  const state = store?.projection.value ?? { status: 'not-loaded' };
  const delayed = useDelayedLoading(state);
  if (!store) return null;
  const target = { turn_event_id: turnId, side };
  const rows = store.forTarget(target);
  const emojis = [...new Set(rows.map(row => row.emoji))];
  const close = () => setOpen(null);
  return (
    <div class="reaction-row" data-side={side}>
      <ArrivalList items={emojis} keyOf={emoji => emoji} arrived={unmarked}>
        {emoji => {
          const group = rows.filter(row => row.emoji === emoji);
          return (
            <button type="button" class="pill-bar-btn" data-mine={group.some(row => row.mine) || undefined}
              aria-label={`Show reactions: ${emoji}`} aria-haspopup="dialog" aria-expanded={open?.kind === 'details' && open.anchor.dataset.emoji === emoji}
              data-emoji={emoji} onClick={e => setOpen(open ? null : { kind: 'details', anchor: e.currentTarget })}>
              {emoji}{group.length > 1 && ` ${group.length}`}
            </button>
          );
        }}
      </ArrivalList>
      <LoadingFade showSkeleton={delayed} skeleton={<SkeletonProvider><SkBlock circle w="1.5rem" h="1.5rem" /></SkeletonProvider>}>
        <button type="button" class="icon-btn reaction-add" aria-label="Add reaction" data-tooltip="Add reaction"
          aria-haspopup="dialog" aria-expanded={open?.kind === 'picker'} disabled={state.status !== 'loaded'}
          onClick={e => {
            const anchor = e.currentTarget;
            pending.current?.cancel();
            if (open) return close();
            pending.current = whenLoaded(EmojiPicker, () => {
              if (anchor.isConnected) setOpen({ kind: 'picker', anchor });
            }, anchor);
          }}>+</button>
      </LoadingFade>
      {open?.kind === 'picker' && <EmojiPicker anchor={open.anchor} close={close} choose={emoji => store.add(target, emoji)} />}
      {open?.kind === 'details' && <ReactionDetailsModal anchor={open.anchor} close={close} rows={rows} store={store} />}
    </div>
  );
}
