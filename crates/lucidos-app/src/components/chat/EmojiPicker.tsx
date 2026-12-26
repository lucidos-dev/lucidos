import { useMemo, useRef, useState } from 'preact/hooks';
import emojiData from 'unicode-emoji-json/data-by-emoji.json';
import { anchoredPanelStyle, useAnchoredPosition } from '../../hooks/useAnchoredPopover';
import { showToast } from '../../store/store';
import { Overlay } from '../shared/Overlay';
import { SearchField } from '../shared/SearchField';
import { SurfaceHead } from '../shared/Surface';

const frequencyKey = 'lucidos.reaction-frequency';
const names = new Map(Object.entries(emojiData).map(([emoji, data]) => [emoji, data.name]));
const pageSize = 96;

function frequencies(): Record<string, number> {
  try {
    const values = JSON.parse(localStorage.getItem(frequencyKey) ?? '{}');
    return Object.fromEntries(Object.entries(values).filter(([, count]) => Number.isSafeInteger(count))) as Record<string, number>;
  } catch {
    showToast("Couldn't read frequently used emoji.", 'error');
    return {};
  }
}

function remember(emoji: string) {
  const counts = frequencies();
  counts[emoji] = (counts[emoji] ?? 0) + 1;
  try {
    localStorage.setItem(frequencyKey, JSON.stringify(counts));
  } catch {
    showToast("Couldn't save frequently used emoji.", 'error');
  }
}

export function emojiChoices(query: string, counts: Record<string, number>) {
  const search = query.trim().toLowerCase();
  const matches = [...names.keys()].filter(emoji => emoji.includes(search) || names.get(emoji)!.toLowerCase().includes(search));
  if (search && !names.has(search) && /^\p{Extended_Pictographic}/u.test(search)
    && typeof Intl.Segmenter === 'function' && [...new Intl.Segmenter().segment(search)].length === 1) matches.unshift(search);
  if (!search) {
    for (const emoji of Object.keys(counts)) if (!names.has(emoji)) matches.push(emoji);
    matches.sort((a, b) => (counts[b] ?? 0) - (counts[a] ?? 0));
  }
  return matches;
}

export function EmojiPicker({ anchor, close, choose }: {
  anchor: HTMLButtonElement;
  close: () => void;
  choose: (emoji: string) => Promise<boolean>;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const pos = useAnchoredPosition(anchor, panel, '.thread-pane', 'end');
  const [query, setQuery] = useState('');
  const [limit, setLimit] = useState(pageSize);
  const [counts] = useState(frequencies);
  const choices = useMemo(() => emojiChoices(query, counts), [query, counts]);

  async function select(emoji: string) {
    close();
    if (await choose(emoji)) remember(emoji);
  }

  return (
    <Overlay open anchor={anchor} onClose={close} backdrop={false} portal panelRef={panel}
      panelClass="surface anchored-popover emoji-picker" panelStyle={anchoredPanelStyle(pos)}
      panelRole="dialog" ariaModal panelProps={{ 'aria-label': 'Add reaction' }}>
      <SurfaceHead title="Add reaction" onClose={close} closeLabel="Close emoji picker" />
      <div class="surface-body anchored-popover-body">
        <SearchField placeholder="Search emoji" value={query} onInput={e => {
          setLimit(pageSize);
          setQuery(e.currentTarget.value);
        }} />
        <div class="emoji-grid" key={query} onScroll={e => {
          const grid = e.currentTarget;
          if (limit < choices.length && grid.scrollHeight - grid.scrollTop < grid.clientHeight * 2) setLimit(limit + pageSize);
        }}>
          {choices.slice(0, limit).map(emoji => (
            <button class="icon-btn" type="button" key={emoji} aria-label={names.get(emoji) ?? emoji}
              data-tooltip={names.get(emoji)} onClick={() => void select(emoji)}>{emoji}</button>
          ))}
        </div>
        {!choices.length && <div class="empty-state">No emoji matches</div>}
      </div>
    </Overlay>
  );
}
