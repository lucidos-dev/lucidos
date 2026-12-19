import { useRef, useState } from 'preact/hooks';
import { ApiError } from '../../api/client/_core';
import { diagnosticOptions, downloadDiagnostics, sendDiagnostics, type DiagnosticSent } from '../../api/client/diagnostics';
import { useHidePanelWebviewWhile } from '../../hooks/useHidePanelWebviewWhile';
import { useLoadableFetch } from '../../hooks/useLoadableFetch';
import { ApprovalAttestationCancelled, ApprovalAttestationError } from '../../store/approvalPrompt';
import { showToast } from '../../store/store';
import { diagnosticDialog } from '../../store/diagnostics';
import { copyToClipboard } from '../../utils/clipboard';
import { errorDetail } from '../../utils/errorDetail';
import { downloadBlob } from '../../utils/downloadBlob';
import { AutoTextarea } from './AutoTextarea';
import { DialogMessage } from './DialogMessage';
import { Dropdown, DropdownSkeleton } from './Dropdown';
import { LoadableError } from './LoadableError';
import { LoadingFade } from './LoadingFade';
import { Overlay } from './Overlay';
import { SurfaceHead } from './Surface';

type Result = { kind: 'saved' } | { kind: 'sent'; report: DiagnosticSent };

export function DiagnosticDialog() {
  const request = diagnosticDialog.value;
  useHidePanelWebviewWhile(request !== null);
  return request && <ActiveDiagnosticDialog request={request} />;
}

function ActiveDiagnosticDialog({ request }: { request: NonNullable<typeof diagnosticDialog.value> }) {
  const [retry, setRetry] = useState(0);
  const { loadable, showLoading } = useLoadableFetch(() => {
    return diagnosticOptions(request.context !== null);
  }, [request, retry]);
  const [selectedKey, setSelectedKey] = useState<string>();
  const [note, setNote] = useState('');
  const [working, setWorking] = useState<'send' | 'save' | null>(null);
  const [result, setResult] = useState<Result | null>(null);
  const [failure, setFailure] = useState('');
  const [uncertain, setUncertain] = useState(false);
  const inFlight = useRef(false);
  const options = loadable.status === 'loaded' ? loadable.data : null;
  const selected = options?.destinations.find(option => JSON.stringify(option.destination) === selectedKey)
    ?? options?.destinations.find(option => option.unavailable === null)
    ?? options?.destinations[0];
  const overLimit = options !== null && Array.from(note).length > options.note_max_chars;
  const canSubmit = !!selected && !selected.unavailable && !overLimit && !working;
  const title = request.context === null ? 'Send diagnostics' : 'Report this problem';

  function close() {
    if (inFlight.current) return false;
    diagnosticDialog.value = null;
  }

  async function submit(kind: 'send' | 'save'): Promise<void> {
    if (!canSubmit || inFlight.current || (kind === 'send' && uncertain)) return;
    inFlight.current = true;
    setWorking(kind);
    setFailure('');
    const draft = { destination: selected.destination, context: request.context, note: note || null };
    try {
      if (kind === 'send') {
        setResult({ kind: 'sent', report: await sendDiagnostics(draft, options?.source_pairing_id) });
      } else {
        const blob = await downloadDiagnostics(draft, options?.source_pairing_id);
        downloadBlob(blob, selected.destination.kind === 'maintainer' ? 'diagnostics.age' : 'diagnostics.json.zst');
        setResult({ kind: 'saved' });
      }
    } catch (err) {
      if (err instanceof ApprovalAttestationCancelled) return;
      if (err instanceof ApprovalAttestationError) {
        showToast(`Couldn't ${kind === 'send' ? 'send' : 'save'} diagnostics: ${errorDetail(err)}`, 'error');
        return;
      }
      const definite = err instanceof ApiError
        && (err.httpCode < 500 || (typeof err.body === 'object' && err.body !== null && (err.body as { changed?: unknown }).changed === false));
      if (kind === 'send' && !definite) {
        setUncertain(true);
        setFailure('Lucidos did not receive an answer. Check the recipient before sending again.');
      } else {
        setFailure(err instanceof ApiError ? (err.reason || errorDetail(err)) : errorDetail(err));
      }
    } finally {
      inFlight.current = false;
      setWorking(null);
    }
  }

  return (
    <Overlay open onClose={close} anchor={request.anchor} panelRole="dialog" ariaModal
      panelProps={{ 'aria-label': title }} dataRole="diagnostic-dialog"
      overlayClass="protected-surface" panelClass="surface surface-raised confirm-dialog protected-surface">
      <SurfaceHead title={title} />
      <div class="surface-body dialog-body">
        {result ? (
          <DiagnosticResult result={result} />
        ) : (
          <>
            {request.about && <DialogMessage message={`About: ${request.about}`} />}
            <LoadingFade showSkeleton={showLoading} skeleton={<DropdownSkeleton w="100%" />}>
              {loadable.status === 'failed' && <LoadableError error={loadable.error} noun="diagnostic destinations" onRetry={() => setRetry(retry + 1)} />}
              {options && selected && (
                <>
                  <div class="form-group">
                    <label>Send to</label>
                    <Dropdown ariaLabel="Send to" value={JSON.stringify(selected.destination)}
                      options={options.destinations.map(option => ({
                        value: JSON.stringify(option.destination), label: option.label, disabled: option.unavailable !== null,
                        description: option.unavailable ?? undefined,
                      }))}
                      onChange={setSelectedKey} disabled={working !== null} />
                  </div>
                  {selected.unavailable && <DialogMessage message={selected.unavailable} />}
                  {options.unreachable_gateways.length > 0 && <DialogMessage message={`Unavailable gateways: ${options.unreachable_gateways.join(', ')}`} />}
                  <div class="form-group">
                    <label>What went wrong? (optional)
                      <AutoTextarea value={note} onInput={setNote} disabled={working !== null} placeholder="Describe what you were doing" />
                    </label>
                    {overLimit && <div class="error-text" role="alert">Use at most {options.note_max_chars} characters.</div>}
                  </div>
                  <DialogMessage message={selected.consent + (note ? ` ${options.note_consent}` : '')} />
                </>
              )}
            </LoadingFade>
            {failure && <div class="error-text" role="alert">{failure}</div>}
          </>
        )}
      </div>
      <div class="surface-foot">
        {result ? (
          <>
            {result.kind === 'sent' && result.report.report_code && (
              <button type="button" class="action-btn action-btn-secondary" onClick={() => copyToClipboard(result.report.report_code!, 'Report code copied')}>Copy code</button>
            )}
            <button type="button" class="action-btn" onClick={close}>Done</button>
          </>
        ) : (
          <>
            <button type="button" class="action-btn action-btn-secondary confirm-extra" disabled={!canSubmit} onClick={() => void submit('save')}>
              {working === 'save' ? 'Preparing…' : 'Save to file'}
            </button>
            <button type="button" class="action-btn action-btn-secondary" disabled={working !== null} onClick={close}>Cancel</button>
            <button type="button" class="action-btn" disabled={!canSubmit || uncertain} onClick={() => void submit('send')}>
              {working === 'send' ? 'Sending…' : 'Send'}
            </button>
          </>
        )}
      </div>
    </Overlay>
  );
}

function DiagnosticResult({ result }: { result: Result }) {
  if (result.kind === 'saved') return <DialogMessage message="Diagnostic file downloaded. Nothing was sent." />;
  const { report } = result;
  const headline = report.report_code ? `Sent. Report code ${report.report_code}` : `Sent to ${report.destination}.`;
  const recording = report.recording === 'recorded' ? '' : report.recording === 'pending'
    ? '\n\nThe workspace will record the send when it can.'
    : '\n\nThe workspace could not record the send.';
  return <DialogMessage message={headline + recording} />;
}
