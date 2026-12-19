import { useEffect, useRef, useState } from 'preact/hooks';
import { CTRL_KEY_ID, KEY_ROW, PASTE_KEY_ID, type KeyRowKey } from '../../terminal/keyRow';
import { isImeComposingKey } from '../../utils/ime';
import { createTapGate } from '../../utils/tapGesture';

export function TerminalKeyRow({ ctrlArmed, onPress }: {
  ctrlArmed: boolean;
  onPress: (key: KeyRowKey) => void;
}) {
  const [gate] = useState(createTapGate);
  const held = useRef<{ pointerId: number; key: KeyRowKey } | null>(null);
  const pasteBlocked = useRef(false);

  function cancel(e: PointerEvent): void {
    if (held.current?.pointerId !== e.pointerId) return;
    if (held.current.key.id === PASTE_KEY_ID) pasteBlocked.current = true;
    held.current = null;
    gate.cancel();
  }

  return (
    <div class="terminal-key-row" role="toolbar" aria-label="Terminal keys">
      {KEY_ROW.map((key) => {
        const isPaste = key.id === PASTE_KEY_ID;
        return (
          <button key={key.id} type="button" class="terminal-key" aria-label={key.ariaLabel}
            aria-pressed={key.id === CTRL_KEY_ID ? ctrlArmed : undefined}
            onPointerDown={(e) => {
              if (!e.isPrimary || e.button !== 0) return;
              if (!isPaste) e.preventDefault();
              else pasteBlocked.current = false;
              held.current = { pointerId: e.pointerId, key };
              gate.down(e);
            }}
            onPointerMove={(e) => { if (held.current?.pointerId === e.pointerId) gate.move(e); }}
            onPointerCancel={cancel}
            onPointerLeave={cancel}
            onPointerUp={(e) => {
              const press = held.current;
              if (press?.pointerId !== e.pointerId) return;
              held.current = null;
              gate.move(e);
              const isTap = gate.isTap() && press.key === key;
              if (isPaste) pasteBlocked.current = !isTap;
              else if (isTap) onPress(key);
            }}
            onClick={(e) => {
              if (isPaste) {
                const blocked = pasteBlocked.current;
                pasteBlocked.current = false;
                if (e.detail === 0 || !blocked) onPress(key);
                return;
              }
              if (e.detail === 0) onPress(key);
            }}>
            {key.label}
          </button>
        );
      })}
    </div>
  );
}

export function TerminalPasteBar({ onPaste, onCancel, canSend = true }: {
  onPaste: (text: string) => void;
  onCancel: () => void;
  canSend?: boolean;
}) {
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const [draft, setDraft] = useState('');

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  function submit(): void {
    if (!canSend || !draft) return;
    onPaste(draft);
  }

  return (
    <div class="terminal-key-row terminal-paste-bar" role="region" aria-label="Paste into terminal">
      <textarea
        ref={inputRef}
        class="text-input terminal-paste-input"
        rows={1}
        value={draft}
        aria-label="Paste into terminal"
        placeholder="Tap here and paste"
        onInput={(e) => setDraft(e.currentTarget.value)}
        onPaste={(e) => {
          if (!canSend) return;
          const text = e.clipboardData?.getData('text/plain') ?? '';
          if (!text) return;
          e.preventDefault();
          onPaste(text);
        }}
        onKeyDown={(e) => {
          if (isImeComposingKey(e)) return;
          if (e.key === 'Escape') {
            e.preventDefault();
            onCancel();
          } else if (canSend && e.key === 'Enter' && !e.shiftKey && draft) {
            e.preventDefault();
            submit();
          }
        }}
      />
      <button type="button" class="terminal-key" onClick={onCancel}>Cancel</button>
      <button type="button" class="terminal-key terminal-key-primary" disabled={!canSend || !draft} onClick={submit}>
        Send
      </button>
    </div>
  );
}
