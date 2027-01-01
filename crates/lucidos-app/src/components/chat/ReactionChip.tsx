import { useRef, useState } from 'preact/hooks';
import type { Reaction } from '../../api/client/reactions';
import { isMenuKey, useObjectMenu } from '../shared/useObjectMenu';
import { ReactionEmoji } from './ReactionEmoji';

function listNames(names: string[]): string {
  if (names.length < 2) return names.join('');
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
}

export function ReactionChip({ emoji, rows, arriving, leaving, pulse, toggles, onToggleMine, onDetails }: {
  emoji: string;
  rows: Reaction[];
  arriving: boolean;
  leaving: boolean;
  pulse: number | undefined;
  toggles: boolean;
  onToggleMine: () => void;
  onDetails: (chip: HTMLElement) => void;
}) {
  const menu = useObjectMenu({
    onTap: e => (toggles ? onToggleMine() : onDetails(e.currentTarget as HTMLElement)),
  });
  menu.opener.current = onDetails;
  const [fadesIn] = useState(arriving);
  const count = rows.length;
  const shown = useRef({ count, changed: false });
  if (shown.current.count !== count) shown.current = { count, changed: true };
  const mine = rows.some(row => row.mine);
  const reactors = listNames(rows.map(row => (row.mine ? 'You' : row.label)));
  const motion = leaving ? ' is-leaving' : fadesIn ? ' is-arriving' : '';
  return (
    <button type="button" class={`pill-bar-btn reaction-chip${motion}`} data-emoji={emoji} data-mine={mine || undefined}
      inert={leaving} aria-label={`${emoji} from ${reactors}`} data-tooltip={reactors} aria-keyshortcuts="Shift+F10"
      aria-pressed={toggles ? mine : undefined} aria-haspopup={toggles ? undefined : 'dialog'}
      {...menu.press} onClick={menu.onClick} onKeyDown={e => {
        if (!isMenuKey(e)) return;
        e.preventDefault();
        onDetails(e.currentTarget);
      }}>
      {pulse !== undefined && <span class="reaction-ring" key={`ring-${pulse}`} aria-hidden="true" />}
      <ReactionEmoji emoji={emoji} className={pulse === undefined ? undefined : 'is-pulsing'} key={`emoji-${pulse}`} />
      <span class="reaction-count" key="count">
        <span class={shown.current.changed ? 'is-changed' : undefined} key={count}>{count}</span>
      </span>
    </button>
  );
}
