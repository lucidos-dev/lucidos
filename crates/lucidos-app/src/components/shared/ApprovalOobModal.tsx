import { approvalPrompt } from '../../store/approvalPrompt';
import { useHidePanelWebviewWhile } from '../../hooks/useHidePanelWebviewWhile';
import { copyToClipboard } from '../../utils/clipboard';
import { CopyIcon } from './icons';
import { Overlay } from './Overlay';
import { SurfaceHead } from './Surface';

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

export function ApprovalOobModal() {
  const prompt = approvalPrompt.value;
  useHidePanelWebviewWhile(Boolean(prompt));
  if (!prompt) return null;

  if (prompt.kind === 'webauthn') {
    const enrolling = prompt.mode === 'enroll';
    const primaryLabel = enrolling ? 'Set up passkey' : 'Verify with passkey';
    const bodyCopy = enrolling
      ? 'Create a passkey on this device. Then confirm a one-time code on the host or another confirmed device.'
      : 'Confirm this browser session once to approve permission requests.';
    return (
      <Overlay
        open
        onClose={prompt.cancel}
        overlayClass="protected-surface"
        panelClass="surface surface-raised confirm-dialog protected-surface"
        panelRole="dialog"
        ariaModal
      >
        <SurfaceHead title={enrolling ? 'Set up passkey (step 1 of 2)' : 'Confirm approval session'} />
        <div class="surface-body dialog-body" tabIndex={-1}>
          <p>{bodyCopy}</p>
          {prompt.errorMessage && (
            <p data-role="approval-webauthn-error">{prompt.errorMessage}</p>
          )}
          {!enrolling && prompt.reEnrollPasskey && (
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
        </div>
        <div class="surface-foot">
          <button
            type="button"
            class="action-btn action-btn-secondary"
            data-role="approval-webauthn-cancel"
            onClick={prompt.cancel}
          >
            Cancel
          </button>
          <button
            type="button"
            class="action-btn action-btn-secondary"
            data-role="approval-webauthn-oob"
            disabled={prompt.busy}
            onClick={prompt.useOobCode}
          >
            Use confirmation code
          </button>
          <button
            type="button"
            class="action-btn"
            data-role="approval-webauthn-continue"
            disabled={prompt.busy}
            onClick={prompt.retryWebAuthn}
          >
            {prompt.busy ? 'Waiting…' : primaryLabel}
          </button>
        </div>
      </Overlay>
    );
  }

  const activatingPasskey = prompt.purpose === 'passkey-enrollment';
  return (
    <Overlay
      open
      onClose={prompt.cancel}
      overlayClass="protected-surface"
      panelClass="surface surface-raised confirm-dialog protected-surface"
      panelRole="dialog"
      ariaModal
    >
      <SurfaceHead title={activatingPasskey ? 'Activate passkey (step 2 of 2)' : 'Confirm approval session'} />
      <div class="surface-body dialog-body" tabIndex={-1}>
        <p>
          {activatingPasskey
            ? 'You created a passkey on this device. Confirm this one-time code to activate your passkey and this browser session. Future sessions only need your passkey.'
            : 'Confirm this browser session once to approve permission requests.'}
        </p>
        <p>
          Enter the code under <strong>Settings → Devices</strong> on another confirmed device, or run the command below on the host.
        </p>
        <ApprovalCopyRow value={prompt.code} label="Copy confirmation code" />
        <ApprovalCopyRow value={`lucidos approvals confirm ${prompt.code}`} label="Copy confirmation command" />
        <p>
          Waiting for confirmation (code expires in {Math.ceil(prompt.expiresInSecs / 60)} min).
        </p>
      </div>
      <div class="surface-foot">
        <button
          type="button"
          class="action-btn action-btn-secondary"
          data-role="approval-oob-cancel"
          onClick={prompt.cancel}
        >
          Cancel
        </button>
      </div>
    </Overlay>
  );
}
