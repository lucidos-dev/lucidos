import { useEffect, useState } from 'preact/hooks';
import type { GitHubCopilotSignInState, GitHubCopilotStatus } from '../../api/client';
import { openUrlOutsideApp } from '../../store/actions/artifacts';
import {
  githubCopilotStatus,
  loadGitHubCopilotStatus,
  pollGitHubCopilotOnce,
  submitGitHubCopilotDeviceStart,
  submitGitHubCopilotSignOut,
} from '../../store/actions/githubCopilot';
import { providerAnchor } from '../../store/modelProviders';
import { preferences } from '../../store/store';
import { Disclosure } from '../shared/Disclosure';
import { DisclosureChevron } from '../shared/DisclosureChevron';
import { LoadableError } from '../shared/LoadableError';
import { ProviderBlock } from './ProviderBlock';
import { runTimeout } from '../../store/workspaceRun';

export function GitHubCopilotSettings() {
  preferences.value;
  const loadable = githubCopilotStatus.value;
  useEffect(() => {
    if (githubCopilotStatus.value.status === 'not-loaded') void loadGitHubCopilotStatus();
  }, []);

  const status = loadable.status === 'loaded' ? loadable.data : null;
  const account = status?.account ?? null;

  return (
    <ProviderBlock
      id="github-copilot"
      label="GitHub Copilot"
      anchor={providerAnchor('github-copilot')}
      hasStoredConfig={!!account || !!status?.unusable_account}
      explainer={
        <>
          <p>
            Serves registered Claude, GPT, Gemini, and Grok models on the{' '}
            <strong>github-copilot</strong> provider through your GitHub Copilot
            subscription, for both chat and Pi coding-agent threads.
          </p>
          <p>
            Lucidos signs in with GitHub's device code flow and keeps the token
            encrypted inside the engine. No token ever enters the Pi subprocess
            or sandbox.
          </p>
        </>
      }
      detail={account && (
        <span class="list-row-details">
          {account.github_login ? `signed in as ${account.github_login}` : 'signed in'}
        </span>
      )}
      actions={account && (
        <button
          class="action-btn action-btn-danger"
          onClick={() => void submitGitHubCopilotSignOut()}
        >
          Sign out
        </button>
      )}
    >
      {loadable.status === 'failed' ? (
        <LoadableError
          noun="GitHub Copilot status"
          error={loadable.error}
          onRetry={() => void loadGitHubCopilotStatus()}
        />
      ) : (
        <CopilotRows status={status} />
      )}
    </ProviderBlock>
  );
}

function CopilotRows({ status }: { status: GitHubCopilotStatus | null }) {
  if (status?.sign_in.state === 'pending') {
    return <PendingRows pending={status.sign_in} />;
  }
  if (status?.account) {
    return (
      <>
        {status.account.github_login && (
          <div class="settings-row">
            <span class="settings-row-label">Account</span>
            <span>{status.account.github_login}</span>
          </div>
        )}
        <div class="settings-row">
          <span class="settings-row-label">Host</span>
          <span>{status.account.enterprise_domain ?? 'github.com'}</span>
        </div>
      </>
    );
  }
  const failedError = status?.sign_in.state === 'failed' ? status.sign_in.error : null;
  const failedDomain = status?.sign_in.state === 'failed' ? (status.sign_in.enterprise_domain ?? '') : '';
  return (
    <>
      {status?.unusable_account && (
        <p class="settings-field-error" role="alert">
          {status.unusable_account}
        </p>
      )}
      <SignInRows loaded={status !== null} failedError={failedError} initialDomain={failedDomain} />
    </>
  );
}

function SignInRows({ loaded, failedError, initialDomain }: {
  loaded: boolean;
  failedError: string | null;
  initialDomain: string;
}) {
  const [starting, setStarting] = useState(false);
  const [domainOpen, setDomainOpen] = useState(!!initialDomain);
  const [domain, setDomain] = useState(initialDomain);

  async function signIn() {
    setStarting(true);
    try {
      await submitGitHubCopilotDeviceStart(domain.trim() || undefined);
    } finally {
      setStarting(false);
    }
  }

  return (
    <>
      {failedError && (
        <p class="settings-field-error" role="alert">
          {failedError}
        </p>
      )}
      <div class="settings-row">
        <span class="settings-row-label" />
        <button
          class="action-btn action-btn-confirm"
          disabled={!loaded || starting}
          onClick={() => void signIn()}
        >
          {failedError ? 'Try again' : 'Sign in with GitHub'}
        </button>
      </div>
      <div class="settings-row">
        <span class="settings-row-label" />
        <button
          type="button"
          class="settings-disclosure-toggle"
          aria-expanded={domainOpen}
          onClick={() => setDomainOpen(!domainOpen)}
        >
          <DisclosureChevron open={domainOpen} /> GitHub Enterprise domain
        </button>
      </div>
      <Disclosure open={domainOpen}>
        <div class="settings-row">
          <span class="settings-row-label">Domain</span>
          <input
            type="text"
            class="settings-text-input"
            placeholder="company.ghe.com"
            value={domain}
            onInput={(e) => setDomain((e.target as HTMLInputElement).value)}
          />
        </div>
        <p class="settings-row-note">
          Leave blank for github.com (including SAML SSO and EMU accounts).
        </p>
      </Disclosure>
    </>
  );
}

type PendingSignIn = Extract<GitHubCopilotSignInState, { state: 'pending' }>;

function PendingRows({ pending }: { pending: PendingSignIn }) {
  const [copied, setCopied] = useState(false);
  const expires = new Date(pending.expires_at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;

    function schedule(intervalSecs: number) {
      timer = runTimeout(async () => {
        const next = await pollGitHubCopilotOnce();
        if (cancelled) return;
        if (next === null) {
          schedule(intervalSecs);
        } else if (next.sign_in.state === 'pending') {
          schedule(next.sign_in.interval_secs);
        }
      }, Math.max(1, intervalSecs) * 1000);
    }

    schedule(pending.interval_secs);
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [pending.user_code, pending.expires_at]);

  async function copyCode() {
    try {
      await navigator.clipboard?.writeText(pending.user_code);
      setCopied(true);
      runTimeout(() => setCopied(false), 2000);
    } catch {}
  }

  return (
    <>
      <p class="settings-row-note">
        Open GitHub and enter this code to approve sign-in. It works until {expires}.
      </p>
      <div class="settings-row">
        <span class="settings-row-label">Code</span>
        <code class="claude-gateway-code">{pending.user_code}</code>
      </div>
      <div class="settings-row">
        <span class="settings-row-label" />
        <button
          type="button"
          class="action-btn action-btn-secondary"
          onClick={() => void copyCode()}
        >
          {copied ? 'Copied' : 'Copy code'}
        </button>
        <button
          type="button"
          class="action-btn action-btn-confirm"
          onClick={() => openUrlOutsideApp(pending.verification_uri)}
        >
          Open GitHub
        </button>
        <button
          type="button"
          class="action-btn action-btn-secondary"
          onClick={() => void submitGitHubCopilotSignOut()}
        >
          Cancel
        </button>
      </div>
    </>
  );
}
