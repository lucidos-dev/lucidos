import { detailsExpanded, showToast } from '../../store/store';
import { activeExchanges } from '../../store/activeExchanges';
import { responseBody } from '../../store/event-rendering';
import { exchangeResponseEvents, type Exchange } from '../../store/thread-events';
import type { ResponseEvent } from '../../store/types';
import { copyToClipboard } from '../../utils/clipboard';

function trimKeepingIndent(markdown: string): string {
  return markdown.trimEnd().replace(/^(?:[^\S\n]*\n)+/, '');
}

export function shownReplyText(events: ResponseEvent[], showDetails: boolean): string {
  return responseBody(events, { showSteps: false, showDetails, rowsHidden: 0 })
    .flatMap(section => section.rows)
    .flatMap(row => (row.kind === 'text' && row.open ? [trimKeepingIndent(row.event.md)] : []))
    .join('\n\n');
}

export function lastResponseText(exchanges: readonly Exchange[], showDetails: boolean): string | null {
  for (let i = exchanges.length - 1; i >= 0; i--) {
    const text = shownReplyText(exchangeResponseEvents(exchanges[i]), showDetails);
    if (text) return text;
  }
  return null;
}

export function copyReply(text: string): void {
  void copyToClipboard(text, 'Response copied');
}

export function copyLastResponse(): void {
  const text = lastResponseText(activeExchanges.value, detailsExpanded.value);
  if (text === null) {
    showToast('This thread has no response to copy yet.', 'info');
    return;
  }
  copyReply(text);
}
