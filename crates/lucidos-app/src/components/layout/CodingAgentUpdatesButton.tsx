import { useRef } from 'preact/hooks';
import {
  codingAgentUpdatesAnchor, codingAgentUpdatesRunning, visibleCodingAgentUpdates,
} from '../../store/codingAgentUpdates';
import { GlyphBadge } from '../shared/GlyphBadge';
import { DownloadIcon } from '../shared/icons';

export function CodingAgentUpdatesButton() {
  const trigger = useRef<HTMLButtonElement>(null);
  const rows = visibleCodingAgentUpdates.value;
  if (rows.length === 0) return null;
  const running = codingAgentUpdatesRunning.value;
  const count = rows.filter((row) => row.update_pending && !row.skipped).length;
  const anchor = codingAgentUpdatesAnchor.value;

  return (
    <button
      ref={trigger}
      type="button"
      class="icon-btn header-icon coding-agent-updates-trigger"
      aria-label="Coding agent updates"
      aria-haspopup="dialog"
      aria-expanded={anchor !== null && anchor === trigger.current}
      data-tooltip="Updates"
      onClick={(event) => {
        event.stopPropagation();
        const button = event.currentTarget;
        codingAgentUpdatesAnchor.value = anchor === button ? null : button;
      }}
    >
      {running ? <span class="mini-spinner" aria-hidden="true" /> : <DownloadIcon />}
      {!running && count > 0 && (
        <GlyphBadge class="badge coding-agent-updates-badge" aria-hidden="true">{count}</GlyphBadge>
      )}
    </button>
  );
}
