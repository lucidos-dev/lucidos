import { approvalOobPrompt } from '../../store/approvalKey';
import { useHidePanelWebviewWhile } from '../../hooks/useHidePanelWebviewWhile';
import { Overlay } from './Overlay';
import { SurfaceHead } from './Surface';

export function ApprovalOobModal() {
  const prompt = approvalOobPrompt.value;
  useHidePanelWebviewWhile(Boolean(prompt));
  if (!prompt) return null;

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
