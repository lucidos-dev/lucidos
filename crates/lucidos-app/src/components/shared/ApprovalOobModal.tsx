import type { ComponentChildren } from 'preact';
import { approvalPrompt, type PairingApprovalPrompt } from '../../store/approvalPrompt';
import { useHidePanelWebviewWhile } from '../../hooks/useHidePanelWebviewWhile';
import { copyToClipboard } from '../../utils/clipboard';
import { CopyIcon } from './icons';
import { Overlay } from './Overlay';
import { SurfaceHead } from './Surface';

const sessionTitle = 'Confirm approval session';
const sessionCopy = 'Confirm this browser session once to approve permission requests.';
const setupTitle = 'Set up approvals on this device';

function ApprovalCopyRow({ value, label }: { value: string; label: string }) {
  return (
    <div class="approval-oob-copy-row">
      <code>{value}</code>
      <button
        type="button"
        class="icon-btn"
        aria-label={label}
        data-tooltip={label}
        onClick={() => copyToClipboard(value)}
      >
        <CopyIcon />
      </button>
    </div>
  );
}

function ApprovalDialog({ title, onClose, children, actions }: {
  title: string;
  onClose: () => void | false;
  children: ComponentChildren;
  actions: ComponentChildren;
}) {
  return (
    <Overlay
      open
      onClose={onClose}
      overlayClass="protected-surface"
      panelClass="surface surface-raised confirm-dialog protected-surface"
      panelRole="dialog"
      panelProps={{ 'aria-label': title }}
      ariaModal
    >
      <SurfaceHead title={title} />
      <div class="surface-body dialog-body" tabIndex={-1}>{children}</div>
      <div class="surface-foot">{actions}</div>
    </Overlay>
  );
}

export function ApprovalOobModal(props: { prompt?: PairingApprovalPrompt | null } = {}) {
  const prompt = props.prompt === undefined ? approvalPrompt.value : props.prompt;
  useHidePanelWebviewWhile(Boolean(prompt));
  if (!prompt) return null;

  if (prompt.kind === 'pairing-setup') {
    return (
      <ApprovalDialog title={setupTitle} onClose={() => false} actions={<>
        <button type="button" class="action-btn action-btn-secondary" disabled={prompt.state === 'creating'} onClick={prompt.later}>Later</button>
        <button type="button" class="action-btn" disabled={prompt.state !== 'ready'} onClick={prompt.createPasskey}>
          {prompt.state === 'creating' ? 'Waiting…' : 'Create passkey'}
        </button>
      </>}>
        <p>Create a passkey so this device can answer permission requests. Next time, Face ID or your fingerprint is enough.</p>
        {prompt.errorMessage && <p role="alert">{prompt.errorMessage}</p>}
      </ApprovalDialog>
    );
  }

  if (prompt.kind === 'pairing-result') {
    return (
      <ApprovalDialog title={setupTitle} onClose={() => false} actions={
        <button type="button" class="action-btn" onClick={prompt.continueToWorkspace}>Continue</button>
      }>
        <p role="status">{prompt.result === 'enrolled'
          ? 'This device can now answer permission requests'
          : 'Setup timed out. You can set up approvals from the workspace.'}</p>
        {prompt.errorMessage && <p role="alert">{prompt.errorMessage}</p>}
      </ApprovalDialog>
    );
  }

  if (prompt.kind === 'pair-again') {
    return (
      <ApprovalDialog title="This device can't approve yet" onClose={prompt.cancel} actions={<>
        <button type="button" class="action-btn action-btn-secondary" disabled={prompt.busy} onClick={prompt.useCode}>
          {prompt.busy ? 'Waiting…' : 'Use a code'}
        </button>
        {prompt.useSessionCode && (
          <button type="button" class="action-btn action-btn-secondary" disabled={prompt.busy} onClick={prompt.useSessionCode}>Use a session code</button>
        )}
        <button type="button" class="action-btn" onClick={prompt.cancel}>Close</button>
      </>}>
        <p>On a device that can approve, such as Lucidos on your Mac, revoke this device under Settings → Devices. Then reopen Lucidos here, and pair it again from Settings → Access → Pair a device.</p>
        {prompt.errorMessage && <p role="alert">{prompt.errorMessage}</p>}
      </ApprovalDialog>
    );
  }

  if (prompt.kind === 'webauthn') {
    return (
      <ApprovalDialog title={sessionTitle} onClose={prompt.cancel} actions={<>
        <button type="button" class="action-btn action-btn-secondary" data-role="approval-webauthn-cancel" onClick={prompt.cancel}>Cancel</button>
        <button type="button" class="action-btn action-btn-secondary" data-role="approval-webauthn-oob" disabled={prompt.busy} onClick={prompt.useOobCode}>Use confirmation code</button>
        <button type="button" class="action-btn" data-role="approval-webauthn-continue" disabled={prompt.busy} onClick={prompt.retryWebAuthn}>
          {prompt.busy ? 'Waiting…' : 'Verify with passkey'}
        </button>
      </>}>
        <p>{sessionCopy}</p>
        {prompt.errorMessage && <p data-role="approval-webauthn-error">{prompt.errorMessage}</p>}
        {prompt.reEnrollPasskey && (
          <button
            type="button"
            class="accent-link approval-webauthn-reenroll"
            data-role="approval-webauthn-reenroll"
            disabled={prompt.busy}
            onClick={prompt.reEnrollPasskey}
          >
            Passkey missing? Set up a new passkey
          </button>
        )}
      </ApprovalDialog>
    );
  }

  const activatingPasskey = prompt.purpose === 'passkey-enrollment';
  return (
    <ApprovalDialog title={activatingPasskey ? 'Activate passkey (step 2 of 2)' : sessionTitle} onClose={prompt.cancel} actions={
      <button type="button" class="action-btn action-btn-secondary" data-role="approval-oob-cancel" onClick={prompt.cancel}>Cancel</button>
    }>
      <p>
        {activatingPasskey
          ? 'You created a passkey on this device. Confirm this one-time code to activate your passkey and this browser session. Future sessions only need your passkey.'
          : sessionCopy}
      </p>
      <p>
        Enter the code under <strong>Settings → Devices</strong> on another confirmed device, or run the command below on the host.
      </p>
      <ApprovalCopyRow value={prompt.code} label="Copy confirmation code" />
      <ApprovalCopyRow value={`lucidos approvals confirm ${prompt.code}`} label="Copy confirmation command" />
      <p>Waiting for confirmation (code expires in {Math.ceil(prompt.expiresInSecs / 60)} min).</p>
    </ApprovalDialog>
  );
}
