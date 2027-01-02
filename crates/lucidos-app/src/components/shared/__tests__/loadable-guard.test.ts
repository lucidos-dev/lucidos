import { describe, it, expect } from 'vitest';
import { exemptionProblems, rawSourceOf, scanSources, type Exemption } from './loading-guard-scan';


const API_READ = /^(get|fetch|list|search|browse)[A-Z]/;

function apiReadsImported(code: string): string[] {
  const reads: string[] = [];
  for (const [, names] of code.matchAll(/import\s*\{([^}]*)\}\s*from\s*'(?:\.\.?\/)+api\/[^']*'/g)) {
    for (const raw of names.split(',')) {
      const name = raw.trim().replace(/\s+as\s+\w+$/, '');
      if (!name.startsWith('type ') && API_READ.test(name)) reads.push(name);
    }
  }
  return reads;
}

function holdsLoadable(code: string): boolean {
  return /\bLoadable\b|\buseLoadableFetch\b|\btoFailed\b|status:\s*'loaded'|IfFresh\b/.test(code);
}

function hasLoadingFlagState(code: string): boolean {
  return /\[\s*\w*[lL]oading\w*\s*,\s*set\w*\s*\]\s*=\s*useState\b/.test(code);
}

const READ_EXEMPT: Record<string, Exemption> = {
  'components/chat/SuccessorCard.tsx': { tag: 'best-effort', why: 'an unasked offer that is simply absent when the context is unreadable' },
  'components/chat/useChatRungState.ts': { tag: 'best-effort', why: 'asks what a switch costs on a pick; gives up on the check and switches anyway on failure. The ladder it draws is the shared chatLadder Loadable' },
  'components/credentials/CredentialItem.tsx': { tag: 'returns-value', why: 'copies a secret on a press; failure toasts' },
  'components/picker/remoteControl.ts': { tag: 'returns-value', why: 'probes the control hop and returns the refusal, which the picker footer shows as the reason its actions are off' },
  'components/settings/BackupKeyPanel.tsx': { tag: 'returns-value', why: 'reveals the legacy backup key on a press, for the switch screen; failure toasts' },
  'components/settings/SettingsView.tsx': { tag: 'returns-value', why: 'hands the read to AllowlistEditor, which holds the Loadable' },
  'components/settings/StandingDeniesSection.tsx': { tag: 'returns-value', why: 'hands the read to AllowlistEditor, which holds the Loadable' },
  'components/shared/WorkspaceClientMismatchDialog.ts': { tag: 'best-effort', why: 'a bounded lookup for the optional direct-open link. Close is available if it fails' },
  'components/terminal/TerminalView.tsx': { tag: 'returns-value', why: 'the status read picks a TerminalPhase, whose checking and failed arms draw the wait and the error' },
  'store/actions/app-badge.ts': { tag: 'best-effort', why: 'cross-workspace unread count for the icon badge' },
  'store/actions/backgroundActivity.ts': { tag: 'best-effort', why: 'embedding download progress probe; SSE carries the live truth' },
  'store/actions/cross-workspace.ts': { tag: 'returns-value', why: 'resolves a peer workspace URL for its caller' },
  'store/actions/event-navigation.ts': { tag: 'returns-value', why: 'looks up the thread owning an event for a jump' },
  'store/actions/form-requests.ts': { tag: 'best-effort', why: 'offers an open form request on each stream open' },
  'store/actions/judge-gate.ts': { tag: 'returns-value', why: 'looks up the waiting judge card to open on a notification tap; failure toasts' },
  'store/actions/notify-when-needed-offer.ts': { tag: 'best-effort', why: 'checks workspace decline preference before showing the optional Notify When Needed offer' },
  'store/actions/push.ts': { tag: 'returns-value', why: "reads the gateway's HTTPS origin for the enable-push failure toast" },
  'store/actions/repoSelectionRestore.ts': { tag: 'returns-value', why: 'hands the selected change to repository context, which holds the Loadable; restore failures toast' },
  'store/actions/slowness.ts': { tag: 'best-effort', why: 'a slowness banner that is simply absent when unmeasurable' },
  'store/actions/update-relay.ts': { tag: 'best-effort', why: 'update relay status rides the release check; a watch has its own give-up bound' },
  'store/actions/widget-actions.ts': { tag: 'returns-value', why: 'reads a widget by id to open it in Canvas; failure toasts' },
  'store/actions/workspace-label.ts': { tag: 'best-effort', why: 'startup probe for the display name, with a fallback' },
  'store/workspaceCheck.ts': { tag: 'returns-value', why: 'asks a destination whether a switch can enter it, and returns the answer; a destination that does not answer toasts' },
  'store/bootstrapRequester.ts': { tag: 'returns-value', why: 'hands each slice body to its slice, whose own signal holds the Loadable' },
};

const sources = ['components', 'store', 'hooks'].flatMap((d) => scanSources(d, ['.ts', '.tsx']));

describe('loadable guard scanners', () => {
  it('finds API reads among the imports, and skips writes and types', () => {
    const code = "import { getThing, saveThing, type ListResult, listRows as rows } from '../../api/client';";
    expect(apiReadsImported(code)).toEqual(['getThing', 'listRows']);
    expect(apiReadsImported("import { getThing } from '../store/store';")).toEqual([]);
  });

  it('spots a loading flag held beside the data', () => {
    expect(hasLoadingFlagState('const [loading, setLoading] = useState(false);')).toBe(true);
    expect(hasLoadingFlagState('const [isLoadingMore, setIsLoadingMore] = useState(false);')).toBe(true);
    expect(hasLoadingFlagState('const [saving, setSaving] = useState(false);')).toBe(false);
  });

  it('recognises a Loadable holder', () => {
    expect(holdsLoadable("setRows({ status: 'loaded', data })")).toBe(true);
    expect(holdsLoadable('const [rows, setRows] = useState<Row[] | null>(null);')).toBe(false);
  });
});

describe('loadable guard', () => {
  it('holds every API read in a Loadable', () => {
    const bareReads = new Set(sources.filter((f) => apiReadsImported(f.code).length > 0 && !holdsLoadable(f.code)).map((f) => f.path));
    const flags = new Set(sources.filter((f) => f.path.startsWith('components/') && hasLoadingFlagState(f.code)).map((f) => f.path));
    const all = new Set([...bareReads, ...flags]);

    const excused = (p: string) => !!READ_EXEMPT[p] && !flags.has(p);
    expect([...all].filter((p) => !excused(p)), 'hold the read in a Loadable<T> (frontend.md § Async Data Loading)').toEqual([]);
    expect([...exemptionProblems(READ_EXEMPT, bareReads, rawSourceOf)]).toEqual([]);
  });
});
