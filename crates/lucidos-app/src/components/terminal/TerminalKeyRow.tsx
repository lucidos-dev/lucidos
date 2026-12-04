import { useRef, useState } from 'preact/hooks';
import { CTRL_KEY_ID, KEY_ROW, type KeyRowKey } from '../../terminal/keyRow';
import { createTapGate } from '../../utils/tapGesture';

export function TerminalKeyRow({ ctrlArmed, onPress }: {
  ctrlArmed: boolean;
  onPress: (key: KeyRowKey) => void;
}) {
  const [gate] = useState(createTapGate);
  const held = useRef<{ pointerId: number; key: KeyRowKey } | null>(null);

  function cancel(e: PointerEvent): void {
    if (held.current?.pointerId !== e.pointerId) return;
    held.current = null;
    gate.cancel();
  }

  return (
    <div class="terminal-key-row" role="toolbar" aria-label="Terminal keys">
      {KEY_ROW.map((key) => (
        <button key={key.id} type="button" class="terminal-key" aria-label={key.ariaLabel}
          aria-pressed={key.id === CTRL_KEY_ID ? ctrlArmed : undefined}
          onPointerDown={(e) => {
            if (!e.isPrimary || e.button !== 0) return;
            e.preventDefault();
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
            if (gate.isTap() && press.key === key) onPress(key);
          }}
          onClick={(e) => { if (e.detail === 0) onPress(key); }}>
          {key.label}
        </button>
      ))}
    </div>
  );
}
