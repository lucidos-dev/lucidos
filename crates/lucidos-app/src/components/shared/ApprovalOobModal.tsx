import { approvalPrompt } from '../../store/approvalPrompt';
import { useHidePanelWebviewWhile } from '../../hooks/useHidePanelWebviewWhile';
import { Overlay } from './Overlay';
import { SurfaceHead } from './Surface';

export function ApprovalOobModal() {
  const prompt = approvalPrompt.value;
  useHidePanelWebviewWhile(Boolean(prompt));
  if (!prompt) return null;

  if (prompt.kind === 'webauthn') {
    const primaryLabel = prompt.mode === 'assert' ? 'Verify with passkey' : 'Set up passkey';
    const bodyCopy = prompt.mode === 'enroll'
      ? 'Confirm this browser session with a one-time code to approve permission requests. Setting up a passkey also requires that code once, then lets future sessions verify with your passkey.'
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
        <SurfaceHead title="Confirm approval session" />
        <div class="surface-body dialog-body" tabIndex={-1}>
          <p>{bodyCopy}</p>
          {prompt.errorMessage && (
            <p data-role="approval-webauthn-error">{prompt.errorMessage}</p>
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

  return (
    <Overlay
      open
      onClose={prompt.cancel}
      overlayClass="protected-surface"
      panelClass="surface surface-raised confirm-dialog protected-surface"
      panelRole="dialog"
      ariaModal
    >
      <SurfaceHead title="Confirm approval session" />
      <div class="surface-body dialog-body" tabIndex={-1}>
        <p>
          Confirm this browser session once to approve permission requests. Run this command on the
          host, or enter the code under <strong>Settings → Devices</strong> on another confirmed
          device:
        </p>
        <p>
          <code>lucidos approvals confirm {prompt.code}</code>
        </p>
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
