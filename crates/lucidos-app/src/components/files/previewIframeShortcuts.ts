
import { dispatchPreviewIframeShortcut } from '../../hooks/useKeyboardShortcuts';
import { workspaceState } from '../../store/workspaceState';

const onPreviewKeydown = (e: KeyboardEvent) => { dispatchPreviewIframeShortcut(e); };

const bridged = workspaceState(() => new WeakSet<Document>());

export function bridgePreviewIframeShortcuts(iframe: HTMLIFrameElement | null): void {
  if (!iframe) return;
  let doc: Document | null;
  try {
    doc = iframe.contentDocument;
  } catch {
    return;
  }
  if (!doc || bridged.current.has(doc)) return;
  bridged.current.add(doc);
  doc.addEventListener('keydown', onPreviewKeydown, true);
}
