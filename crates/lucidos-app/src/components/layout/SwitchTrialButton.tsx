import { useState } from 'preact/hooks';
import { boundViews } from '../../store/boundViews';
import { openInWorkspace } from '../../store/openInWorkspace';
import { focusedThreadId } from '../../store/store';
import { WORKSPACE_ID } from '../../utils/basePath';

const READABLE_LIMIT_MS = 15_000;

function threadIsReadable(): boolean {
  if (document.querySelector('.thread-skeleton-overlay:not(.is-fading)')) return false;
  const shown = (selector: string) => [...document.querySelectorAll(selector)].some((el) => el.getClientRects().length > 0);
  return shown('.prompt-textarea') && (shown('.thread-view .initiator-body') || !shown('.thread-view'));
}

async function leaveAndEnterAgain(threadId: string): Promise<string> {
  const started = performance.now();
  const before = boundViews.peek().generation;
  await openInWorkspace({ route: WORKSPACE_ID!, threadId, reenter: true });
  const { generation, phase } = boundViews.peek();
  if (generation === before || phase !== 'shown') return 'Did not switch';
  while (!threadIsReadable()) {
    if (performance.now() - started > READABLE_LIMIT_MS) return 'Not readable after 15 s';
    await new Promise(requestAnimationFrame);
  }
  return `Readable after ${Math.round(performance.now() - started)} ms`;
}

// INVARIANT: Shown in a frontend preview only, until the global list can switch (docs/temporary-measures.md).
export function SwitchTrialButton() {
  const [result, setResult] = useState('Switch test');
  const [running, setRunning] = useState(false);
  const threadId = focusedThreadId.value;
  const run = async () => {
    setRunning(true);
    try {
      setResult(await leaveAndEnterAgain(threadId!));
    } finally {
      setRunning(false);
    }
  };
  return (
    <button
      class="action-btn switch-trial-btn"
      style={{ position: 'fixed', right: '0.5rem', top: '40%', zIndex: 'var(--z-float)' }}
      disabled={running || threadId === null}
      onClick={() => { void run(); }}
    >
      {running ? 'Switching…' : result}
    </button>
  );
}
