import { useState } from 'preact/hooks';
import type { ComponentChildren } from 'preact';
import { getCodingAgentBinaries } from '../../api/client';
import type { SuccessorImplementer } from '../../api/client';
import type { CodingAgent } from '../../api/types';
import { useLoadableFetch } from '../../hooks/useLoadableFetch';
import { showToast } from '../../store/store';
import { continueInSuccessor } from '../../store/actions/successor';
import { errorDetail } from '../../utils/errorDetail';

const CAN_SWITCH_TO_CLAUDE: Record<CodingAgent, boolean> = {
  'claude-code': false,
  codex: true,
  pi: false,
  copilot: false,
};

export function ProviderBlockActions({ threadId, sessionCodingAgent, children }: { threadId: string; sessionCodingAgent?: CodingAgent; children?: ComponentChildren }) {
  const [busy, setBusy] = useState(false);
  const { loadable: binaries } = useLoadableFetch(getCodingAgentBinaries, []);
  const claudeUsable = sessionCodingAgent && CAN_SWITCH_TO_CLAUDE[sessionCodingAgent]
    && binaries.status === 'loaded' && binaries.data.claude_code.valid;

  async function proceed(implementer?: SuccessorImplementer): Promise<void> {
    setBusy(true);
    try {
      await continueInSuccessor(threadId, implementer);
    } catch (err) {
      showToast(`Could not continue in a new session: ${errorDetail(err)}`, 'error');
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="exchange-error-actions">
      {children}
      {claudeUsable && (
        <button type="button" class="action-btn action-btn-secondary" disabled={busy} onClick={() => void proceed({ coding_agent: 'claude-code' })}>
          Switch to Claude Code
        </button>
      )}
      <button type="button" class="action-btn" disabled={busy} onClick={() => void proceed()}>
        Continue in a new session
      </button>
    </div>
  );
}
