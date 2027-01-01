import type { ComponentChildren } from 'preact';
import { useCallback, useRef, useState } from 'preact/hooks';
import type { DeviceInfo } from '../../api/types';
import { OverflowMenu, type OverflowMenuContext } from '../shared/OverflowMenu';
import { useSkeleton, SkBlock, SkText } from '../shared/Skeleton';
import { CheckIcon, PasskeyIcon } from '../shared/icons';
import { submittedDeviceName } from './deviceSections';

type RowPush = { enabled: boolean; disabled: boolean; onChange: (enabled: boolean) => void };

type RowProps = {
  name?: string;
  current?: boolean;
  markerClass?: string;
  facts?: string[];
  approval?: DeviceInfo['approval'];
  onSetup?: () => void;
  setupBusy?: boolean;
  push?: RowPush;
  showPushSkeleton?: boolean;
  rename?: { stored: string | null; save: (name: string | null) => void };
  picker?: ComponentChildren;
  menu?: (ctx: OverflowMenuContext) => ComponentChildren;
};

export function DeviceRow({ name = '', current, markerClass, facts, approval, onSetup, setupBusy, push, showPushSkeleton, rename, picker, menu }: RowProps) {
  const skeleton = useSkeleton();
  const [editValue, setEditValue] = useState<string | null>(null);
  const closedRef = useRef(false);
  const inputRef = useCallback((el: HTMLInputElement | null) => {
    if (el) { el.focus(); el.select(); }
  }, []);

  function startEditing() {
    closedRef.current = false;
    setEditValue(name);
  }

  function cancelEdit() {
    closedRef.current = true;
    setEditValue(null);
  }

  function saveEdit() {
    if (!rename || closedRef.current || editValue === null) return;
    cancelEdit();
    const next = submittedDeviceName(rename.stored, name, editValue);
    if (next !== undefined) rename.save(next);
  }

  return (
    <div class={`list-row device-row${current ? ' device-current' : ''}${markerClass ? ` ${markerClass}` : ''}`}>
      <div class="list-row-info">
        <div class="title list-row-name">
          {editValue !== null ? (
            <input
              class="device-name-input"
              type="text"
              aria-label={`Rename ${name}`}
              value={editValue}
              onInput={(e) => setEditValue(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') saveEdit();
                if (e.key === 'Escape') { e.preventDefault(); cancelEdit(); }
              }}
              onBlur={saveEdit}
              data-escape-self
              ref={inputRef}
            />
          ) : <SkText class="device-name" w="9rem">{name}</SkText>}
          {current && <span class="device-badge">This device</span>}
        </div>
        <SkText class="list-row-details" as="div" w="14rem">
          {facts?.map((fact) => <span key={fact}>{fact}</span>)}
        </SkText>
        {approval !== undefined && <ApprovalLine approval={approval} onSetup={onSetup} busy={setupBusy} />}
        {picker && <div class="device-user-picker">{picker}</div>}
      </div>
      <div class="list-row-actions">
        {(push || showPushSkeleton) && <SkBlock w="2.25rem" h="1.25rem" round>
          {push && <>
            <span class={`device-push-label${push.enabled ? '' : ' push-disabled'}`} aria-hidden="true">Push</span>
            <label
              class={`toggle-switch${push.disabled ? ' toggle-switch-disabled' : ''}`}
              data-tooltip={push.disabled ? 'Open Lucidos on that device to enable push' : undefined}
            >
              <input
                type="checkbox"
                aria-label={`Push for ${name}`}
                checked={push.enabled}
                disabled={push.disabled}
                onChange={(e) => push.onChange(e.currentTarget.checked)}
              />
              <span class="toggle-slider" />
            </label>
          </>}
        </SkBlock>}
        <SkBlock w="var(--icon-tap-target)" h="var(--icon-tap-target)" round>
          {!skeleton && (rename || menu) && (
            <OverflowMenu ariaLabel={`Actions for ${name}`} extraClass="row-icon" items={(ctx) => (
              <>
                {rename && <button type="button" role="menuitem" class="thread-overflow-item" onClick={ctx.run(startEditing)}>Rename</button>}
                {menu?.(ctx)}
              </>
            )} />
          )}
        </SkBlock>
      </div>
    </div>
  );
}

export function DeviceRevokeItem({ onClick }: { onClick: (event: MouseEvent) => void }) {
  return <button type="button" role="menuitem" class="thread-overflow-item thread-overflow-item-danger" onClick={onClick}>Revoke access</button>;
}

function ApprovalLine({ approval, onSetup, busy }: {
  approval: NonNullable<DeviceInfo['approval']>;
  onSetup?: () => void;
  busy?: boolean;
}) {
  const approved = approval !== 'none';
  return (
    <div class="list-row-details device-approval">
      <span class={`device-approval-status ${approved ? 'device-approval-ready' : onSetup ? 'device-approval-setup' : ''}`}>
        {approved ? <CheckIcon size="0.75rem" /> : <PasskeyIcon size="0.75rem" />}
        {approval === 'passkey' ? 'Approves with a passkey'
          : approval === 'desktop-key' ? 'Approves with the desktop key' : 'No saved approval key'}
      </span>
      {onSetup && <button type="button" class="accent-link" disabled={busy} onClick={onSetup}>Set up</button>}
    </div>
  );
}
