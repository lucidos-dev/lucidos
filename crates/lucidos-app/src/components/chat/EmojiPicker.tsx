import { useMemo, useRef, useState } from 'preact/hooks';
import { anchoredPanelStyle, useAnchoredPosition } from '../../hooks/useAnchoredPopover';
import { showToast } from '../../store/store';
import { isImeComposingKey } from '../../utils/ime';
import { Overlay } from '../shared/Overlay';
import { SearchField } from '../shared/SearchField';
import { emojiFont, ReactionEmoji } from './ReactionEmoji';
import { EMOJI_SECTIONS, frequentEmoji, searchEmoji, type Emoji, type EmojiCounts } from './emojiSearch';

const frequencyKey = 'lucidos.reaction-frequency';
const pageSize = 96;

const SECTION_ICONS: Record<string, string> = {
  'Animals & Nature': '🐻',
  'Food & Drink': '🍎',
  'Travel & Places': '✈️',
  Activities: '⚽',
  Objects: '💡',
  Symbols: '❤️',
};

function frequencies(): EmojiCounts {
  try {
    const values = JSON.parse(localStorage.getItem(frequencyKey) ?? '{}');
    return Object.fromEntries(Object.entries(values).filter(([, count]) => Number.isSafeInteger(count))) as EmojiCounts;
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

function EmojiGrid({ title, emoji, best }: { title: string; emoji: Emoji[]; best?: Emoji }) {
  return (
    <section class="emoji-section" aria-label={title}>
      <div class="emoji-section-title">{title}</div>
      <div class="emoji-grid" style={{ fontFamily: emojiFont }}>
        {emoji.map(entry => (
          <button class={entry === best ? 'icon-btn is-best' : 'icon-btn'} type="button" key={entry.emoji}
            data-emoji={entry.emoji} aria-label={entry.name} data-tooltip={entry.name}>
            {entry.emoji}
          </button>
        ))}
      </div>
    </section>
  );
}

export function EmojiPicker({ anchor, close, choose }: {
  anchor: HTMLButtonElement;
  close: () => void;
  choose: (emoji: string) => Promise<boolean>;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const pos = useAnchoredPosition(anchor, panel, '.thread-pane', 'end');
  const [query, setQuery] = useState('');
  const [limit, setLimit] = useState(pageSize);
  const [section, setSection] = useState(-1);
  const [counts] = useState(frequencies);
  const searching = query.trim() !== '';
  const results = useMemo(() => searchEmoji(query, counts), [query, counts]);
  const best = results[0];
  const browse = useMemo(() => [
    <EmojiGrid key="frequent" title="Frequently used" emoji={frequentEmoji(counts)} />,
    ...EMOJI_SECTIONS.map(({ title, emoji }) => <EmojiGrid key={title} title={title} emoji={emoji} />),
  ], [counts]);

  async function select(emoji: string) {
    close();
    if (await choose(emoji)) remember(emoji);
  }

  function groupTops(): number[] {
    const sections = scroller.current?.querySelectorAll<HTMLElement>('.emoji-section') ?? [];
    return [...sections].slice(1).map(el => el.offsetTop);
  }

  function onScroll() {
    const box = scroller.current;
    if (!box) return;
    if (!searching) setSection(groupTops().filter(top => top <= box.scrollTop + 1).length - 1);
    else if (limit < results.length && box.scrollHeight - box.scrollTop < box.clientHeight * 2) setLimit(limit + pageSize);
  }

  return (
    <Overlay open anchor={anchor} onClose={close} backdrop={false} portal panelRef={panel}
      panelClass="surface anchored-popover emoji-picker" panelStyle={anchoredPanelStyle(pos)}
      panelRole="dialog" ariaModal panelProps={{ 'aria-label': 'Add reaction' }}>
      <SearchField placeholder="Search emoji…" aria-label="Search emoji" value={query} onInput={e => {
        setLimit(pageSize);
        setSection(-1);
        setQuery(e.currentTarget.value);
      }} onKeyDown={e => {
        if (e.key !== 'Enter' || isImeComposingKey(e) || !best) return;
        e.preventDefault();
        void select(best.emoji);
      }} />
      <div class="emoji-scroll" key={query} ref={scroller} onScroll={onScroll} onClick={e => {
        const picked = (e.target as Element).closest<HTMLElement>('[data-emoji]')?.dataset.emoji;
        if (picked) void select(picked);
      }}>
        {!searching && browse}
        {searching && best && <EmojiGrid title="Results" emoji={results.slice(0, limit)} best={best} />}
        {searching && !best && <div class="empty-state">No emoji matches</div>}
      </div>
      {searching ? best && (
        <div class="emoji-foot">
          <ReactionEmoji emoji={best.emoji} className="emoji-foot-best" />
          <span class="emoji-foot-code">{best.shortcode && `${best.shortcode} · `}⏎ to react</span>
        </div>
      ) : (
        <div class="emoji-foot">
          {EMOJI_SECTIONS.map(({ title, emoji }, index) => (
            <button class="icon-btn" type="button" key={title} aria-label={title} data-tooltip={title}
              aria-current={index === section || undefined}
              onClick={() => scroller.current?.scrollTo({ top: groupTops()[index], behavior: 'instant' })}>
              <ReactionEmoji emoji={SECTION_ICONS[title] ?? emoji[0].emoji} />
            </button>
          ))}
        </div>
      )}
      <button class="visually-hidden" type="button" tabIndex={-1} onClick={close}>Close emoji picker</button>
    </Overlay>
  );
}
