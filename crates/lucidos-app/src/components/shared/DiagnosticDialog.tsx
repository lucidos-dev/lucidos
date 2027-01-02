import { useUnsavedEdit } from '../../hooks/useUnsavedEdit';
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { ApiError } from '../../api/client/_core';
import {
  DIAGNOSTIC_SEND_STAGES, diagnosticOptions, diagnosticSendCanRetry, downloadDiagnostics, sendDiagnostics,
  type DiagnosticSendStage, type DiagnosticSent,
} from '../../api/client/diagnostics';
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
import { CheckIcon } from './icons';
import { LoadableError } from './LoadableError';
import { LoadingFade } from './LoadingFade';
import { Overlay } from './Overlay';
import { progressFillWidth } from './progressBar';
import { SurfaceHead } from './Surface';
import { runInterval } from '../../store/workspaceRun';

type Result = { kind: 'saved' } | { kind: 'sent'; report: DiagnosticSent };
type Working = { startedAt: number } & (
  { kind: 'save' } | { kind: 'send'; label: string; encrypt: boolean; stage: DiagnosticSendStage | null }
);
const PROGRESS_TITLES = { send: 'Sending diagnostics', save: 'Preparing diagnostic file' };
const UNCERTAIN_SEND = 'Lucidos could not confirm delivery. Check the recipient before sending again.';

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
  const [working, setWorking] = useState<Working | null>(null);
  const [result, setResult] = useState<Result | null>(null);
  useUnsavedEdit(note !== '' && result === null);
  const [failure, setFailure] = useState('');
  const [uncertain, setUncertain] = useState(false);
  const inFlight = useRef(false);
  const noteId = useId();
  const panel = useRef<HTMLDivElement>(null);
  const sendButton = useRef<HTMLButtonElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  const doneButton = useRef<HTMLButtonElement>(null);
  const lastAction = useRef<Working['kind'] | null>(null);
  const options = loadable.status === 'loaded' ? loadable.data : null;
  const selected = options?.destinations.find(option => JSON.stringify(option.destination) === selectedKey)
    ?? options?.destinations.find(option => option.unavailable === null)
    ?? options?.destinations[0];
  const overLimit = options !== null && Array.from(note).length > options.note_max_chars;
  const canSubmit = !!selected && !selected.unavailable && !overLimit && !working;
  const title = working ? PROGRESS_TITLES[working.kind] : request.context === null ? 'Send diagnostics' : 'Report this problem';

  const isWorking = working !== null;
  useLayoutEffect(() => {
    if (!lastAction.current) return;
    if (isWorking) {
      panel.current?.focus({ preventScroll: true });
      return;
    }
    const target = result ? doneButton : uncertain || lastAction.current === 'save' ? saveButton : sendButton;
    target.current?.focus({ preventScroll: true });
    lastAction.current = null;
  }, [isWorking, result, failure, uncertain]);

  function close() {
    if (inFlight.current) return false;
    diagnosticDialog.value = null;
  }

  async function submit(kind: Working['kind']): Promise<void> {
    if (!canSubmit || inFlight.current || (kind === 'send' && uncertain)) return;
    inFlight.current = true;
    lastAction.current = kind;
    const startedAt = performance.now();
    const encrypt = selected.destination.kind === 'maintainer';
    setWorking(kind === 'save' ? { kind, startedAt } : { kind, startedAt, encrypt, label: selected.label, stage: null });
    setFailure('');
    const draft = { destination: selected.destination, context: request.context, note: note || null };
    try {
      if (kind === 'send') {
        const report = await sendDiagnostics(draft, options?.source_pairing_id, stage => {
          setWorking(current => current?.kind === 'send' ? { ...current, stage } : current);
        });
        setResult({ kind: 'sent', report });
      } else {
        const blob = await downloadDiagnostics(draft, options?.source_pairing_id);
        downloadBlob(blob, encrypt ? 'diagnostics.age' : 'diagnostics.json.zst');
        setResult({ kind: 'saved' });
      }
    } catch (err) {
      if (err instanceof ApprovalAttestationCancelled) return;
      if (err instanceof ApprovalAttestationError) {
        showToast(`Couldn't ${kind === 'send' ? 'send' : 'save'} diagnostics: ${errorDetail(err)}`, 'error');
        return;
      }
      if (kind === 'send' && !diagnosticSendCanRetry(err)) {
        setUncertain(true);
        setFailure(err instanceof ApiError ? err.reason : '');
      } else {
        setFailure(err instanceof ApiError ? (err.reason || errorDetail(err)) : errorDetail(err));
      }
    } finally {
      inFlight.current = false;
      setWorking(null);
    }
  }

  return (
    <Overlay open onClose={close} anchor={request.anchor} panelRole="dialog" ariaModal panelRef={panel}
      panelProps={{ 'aria-label': title, tabIndex: -1 }} dataRole="diagnostic-dialog"
      overlayClass="protected-surface" panelClass="surface surface-raised confirm-dialog diagnostic-dialog protected-surface">
      {working ? <DiagnosticProgress work={working} title={title} /> : (
        <>
          <SurfaceHead title={title} />
          <div class="surface-body dialog-body">
            {result ? (
              <DiagnosticResult result={result} />
            ) : (
              <>
                {request.about && (
                  <div class="diagnostic-about-card">
                    <div class="diagnostic-about-label">About</div>
                    <DialogMessage message={request.about} />
                  </div>
                )}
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
                          onChange={setSelectedKey} />
                      </div>
                      {selected.unavailable && <DialogMessage message={selected.unavailable} />}
                      {options.unreachable_gateways.length > 0 && <DialogMessage message={`Unavailable gateways: ${options.unreachable_gateways.join(', ')}`} />}
                      <div class="form-group">
                        <label htmlFor={noteId}>What went wrong? (optional)</label>
                        <AutoTextarea id={noteId} value={note} onInput={setNote} placeholder="Describe what you were doing" />
                        {overLimit && <div class="error-text" role="alert">Use at most {options.note_max_chars} characters.</div>}
                      </div>
                      <div class="diagnostic-consent">
                        <DialogMessage message={selected.consent + (note ? ` ${options.note_consent}` : '')} />
                      </div>
                    </>
                  )}
                </LoadingFade>
                {(failure || uncertain) && <div class="error-text" role="alert">{[failure, uncertain && UNCERTAIN_SEND].filter(Boolean).join(' ')}</div>}
              </>
            )}
          </div>
          <div class="surface-foot">
            {result ? (
              <>
                {result.kind === 'sent' && result.report.report_code && (
                  <button type="button" class="action-btn action-btn-secondary" onClick={() => copyToClipboard(result.report.report_code!, 'Report code copied')}>Copy code</button>
                )}
                <button ref={doneButton} type="button" class="action-btn" onClick={close}>Done</button>
              </>
            ) : (
              <>
                <button ref={saveButton} type="button" class="action-btn action-btn-secondary confirm-extra" disabled={!canSubmit} onClick={() => void submit('save')}>Save to file</button>
                <button type="button" class="action-btn action-btn-secondary" onClick={close}>Cancel</button>
                <button ref={sendButton} type="button" class="action-btn" disabled={!canSubmit || uncertain} onClick={() => void submit('send')}>Send</button>
              </>
            )}
          </div>
        </>
      )}
    </Overlay>
  );
}

function DiagnosticProgress({ work, title }: { work: Working; title: string }) {
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    const timer = runInterval(() => setElapsed(Math.floor((performance.now() - work.startedAt) / 1000)), 1000);
    return () => clearInterval(timer);
  }, [work.startedAt]);

  const stages = work.kind === 'send' ? DIAGNOSTIC_SEND_STAGES.filter(stage => work.encrypt || stage !== 'encrypting') : [];
  const reported = work.kind === 'send' && work.stage !== null;
  const firstStageUntilReported = 0;
  const current = work.kind === 'send' && work.stage ? Math.max(0, stages.indexOf(work.stage)) : firstStageUntilReported;
  const labels = work.kind === 'send' ? {
    collecting: 'Collecting snapshot and logs',
    encrypting: 'Encrypting bundle',
    uploading: `Uploading to ${work.label}…`,
    recording: 'Recording receipt',
  } : null;
  const activeLabel = current >= 0 && labels ? labels[stages[current]] : null;
  return (
    <>
      <SurfaceHead title={title} meta={`${elapsed}s`}
        icon={<span class="surface-icon" aria-hidden="true"><span class="mini-spinner" /></span>} />
      <div class="surface-body dialog-body progress-dialog-readout">
        <div class={`progress-bar progress-dialog-bar${reported ? '' : ' progress-bar-indeterminate'}`}
          role="progressbar" aria-label={title} aria-valuemax={reported ? stages.length : undefined}
          aria-valuenow={reported ? current + 1 : undefined} aria-valuetext={activeLabel ?? undefined}>
          <div class="progress-bar-fill" style={reported ? { width: progressFillWidth((current + 1) / stages.length) } : undefined} />
        </div>
        <div role="status" class="visually-hidden">{activeLabel ?? title}</div>
        {labels && (
          <ol class="diagnostic-stage-list" role="list">
            {stages.map((stage, index) => (
              <li key={stage} class="diagnostic-stage-item" aria-current={index === current ? 'step' : undefined}>
                <span class="diagnostic-stage-icon" aria-hidden="true">
                  {index < current ? <CheckIcon /> : index === current ? <span class="mini-spinner" /> : '·'}
                </span>
                {labels[stage]}
              </li>
            ))}
          </ol>
        )}
      </div>
    </>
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
