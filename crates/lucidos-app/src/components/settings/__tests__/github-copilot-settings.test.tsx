// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'preact';
import { act } from 'preact/test-utils';
import type { GitHubCopilotStatus } from '../../../api/client';
import { githubCopilotStatus } from '../../../store/actions/githubCopilot';
import { configuredProviders, preferences, toasts } from '../../../store/store';
import { GitHubCopilotSettings } from '../GitHubCopilotSettings';

const {
  getGitHubCopilotStatus,
  startGitHubCopilotDeviceSignIn,
  pollGitHubCopilotDeviceSignIn,
  signOutOfGitHubCopilot,
  openUrlOutsideApp,
} = vi.hoisted(() => ({
  getGitHubCopilotStatus: vi.fn(),
  startGitHubCopilotDeviceSignIn: vi.fn(),
  pollGitHubCopilotDeviceSignIn: vi.fn(),
  signOutOfGitHubCopilot: vi.fn(),
  openUrlOutsideApp: vi.fn(),
}));

vi.mock('../../../api/client', async (original) => ({
  ...(await original<typeof import('../../../api/client')>()),
  getGitHubCopilotStatus,
  startGitHubCopilotDeviceSignIn,
  pollGitHubCopilotDeviceSignIn,
  signOutOfGitHubCopilot,
}));

vi.mock('../../../store/actions/artifacts', async (original) => ({
  ...(await original<typeof import('../../../store/actions/artifacts')>()),
  openUrlOutsideApp,
}));

let host: HTMLDivElement;

function buttonNamed(name: string): HTMLButtonElement | undefined {
  return [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === name);
}

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  configuredProviders.value = [];
  preferences.value = { status: 'loaded', data: {} };
  githubCopilotStatus.value = { status: 'not-loaded' };
  toasts.value = [];
  getGitHubCopilotStatus.mockReset();
  startGitHubCopilotDeviceSignIn.mockReset();
  pollGitHubCopilotDeviceSignIn.mockReset();
  signOutOfGitHubCopilot.mockReset();
  openUrlOutsideApp.mockReset();
});

afterEach(() => {
  render(null, host);
  host.remove();
  configuredProviders.value = null;
  githubCopilotStatus.value = { status: 'not-loaded' };
  preferences.value = { status: 'not-loaded' };
  vi.useRealTimers();
  vi.restoreAllMocks();
});

async function openBlock() {
  const toggle = host.querySelector('input[type="checkbox"]') as HTMLInputElement | null;
  if (toggle && !toggle.checked) {
    await act(async () => {
      toggle.click();
    });
  }
}

describe('GitHubCopilotSettings', () => {
  it('shows Sign in with GitHub and a collapsed GHE domain field when signed out', async () => {
    const idle: GitHubCopilotStatus = { account: null, sign_in: { state: 'idle' } };
    getGitHubCopilotStatus.mockResolvedValue(idle);

    await act(async () => {
      render(<GitHubCopilotSettings />, host);
    });
    await openBlock();
    await vi.waitFor(() => expect(buttonNamed('Sign in with GitHub')?.disabled).toBe(false));
    const disclosure = host.querySelector('.settings-disclosure-toggle');
    expect(disclosure?.getAttribute('aria-expanded')).toBe('false');
    expect(disclosure?.querySelector('.disclosure-chevron')?.getAttribute('data-open')).toBe('false');
    expect(host.querySelector('input.settings-text-input')).toBeNull();

    await act(async () => {
      (disclosure as HTMLButtonElement).click();
    });
    expect(disclosure?.getAttribute('aria-expanded')).toBe('true');
    expect(disclosure?.querySelector('.disclosure-chevron')?.getAttribute('data-open')).toBe('true');
    const input = host.querySelector('input.settings-text-input') as HTMLInputElement;
    expect(input).not.toBeNull();

    startGitHubCopilotDeviceSignIn.mockResolvedValue({
      state: 'pending',
      enterprise_domain: 'company.ghe.com',
      user_code: 'WXYZ-9876',
      verification_uri: 'https://company.ghe.com/login/device',
      expires_at: new Date(Date.now() + 900_000).toISOString(),
      interval_secs: 5,
    });
    getGitHubCopilotStatus.mockResolvedValue({
      account: null,
      sign_in: {
        state: 'pending',
        enterprise_domain: 'company.ghe.com',
        user_code: 'WXYZ-9876',
        verification_uri: 'https://company.ghe.com/login/device',
        expires_at: new Date(Date.now() + 900_000).toISOString(),
        interval_secs: 5,
      },
    });

    await act(async () => {
      input.value = 'company.ghe.com';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      buttonNamed('Sign in with GitHub')!.click();
    });

    expect(startGitHubCopilotDeviceSignIn).toHaveBeenCalledWith('company.ghe.com');
    await vi.waitFor(() => expect(host.textContent).toContain('WXYZ-9876'));
    expect(buttonNamed('Copy code')).toBeDefined();
    expect(buttonNamed('Open GitHub')).toBeDefined();
  });

  it('says why a saved account is not used, above the sign-in button', async () => {
    const reason = 'The saved GitHub Copilot sign-in uses evil.example.';
    getGitHubCopilotStatus.mockResolvedValue({
      account: null,
      unusable_account: reason,
      sign_in: { state: 'idle' },
    });

    await act(async () => {
      render(<GitHubCopilotSettings />, host);
    });
    await openBlock();
    await vi.waitFor(() => expect(host.textContent).toContain(reason));
    const alert = host.querySelector('[role="alert"]')!;
    const button = buttonNamed('Sign in with GitHub')!;
    expect(alert.textContent).toContain(reason);
    expect(alert.compareDocumentPosition(button)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(host.textContent).not.toContain('lucidos github-copilot sign-in');
  });

  it('polls while pending and transitions to signed-in when approved', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    githubCopilotStatus.value = {
      status: 'loaded',
      data: {
        account: null,
        sign_in: {
          state: 'pending',
          user_code: 'ABCD-1234',
          verification_uri: 'https://github.com/login/device',
          expires_at: new Date(Date.now() + 900_000).toISOString(),
          interval_secs: 5,
        },
      },
    };
    pollGitHubCopilotDeviceSignIn.mockResolvedValue({
      account: {
        enterprise_domain: null,
        github_login: 'octocat',
        signed_in_at: new Date().toISOString(),
      },
      sign_in: { state: 'idle' },
    });

    await act(async () => {
      render(<GitHubCopilotSettings />, host);
    });
    await openBlock();
    expect(host.textContent).toContain('ABCD-1234');

    await act(async () => {
      buttonNamed('Open GitHub')!.click();
    });
    expect(openUrlOutsideApp).toHaveBeenCalledWith('https://github.com/login/device');

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(pollGitHubCopilotDeviceSignIn).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain('octocat');
    expect(buttonNamed('Sign out')).toBeDefined();
  });

  it('keeps polling on subsequent intervals while sign-in remains pending', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const pendingState = {
      account: null,
      sign_in: {
        state: 'pending' as const,
        user_code: 'WXYZ-5678',
        verification_uri: 'https://github.com/login/device',
        expires_at: new Date(Date.now() + 900_000).toISOString(),
        interval_secs: 5,
      },
    };
    githubCopilotStatus.value = { status: 'loaded', data: pendingState };
    pollGitHubCopilotDeviceSignIn
      .mockResolvedValueOnce(pendingState)
      .mockResolvedValueOnce({
        account: {
          enterprise_domain: null,
          github_login: 'octocat',
          signed_in_at: new Date().toISOString(),
        },
        sign_in: { state: 'idle' },
      });

    await act(async () => {
      render(<GitHubCopilotSettings />, host);
    });
    await openBlock();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(pollGitHubCopilotDeviceSignIn).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain('WXYZ-5678');

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(pollGitHubCopilotDeviceSignIn).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain('octocat');
  });

  it('shows inline error with Try again when seat verification fails', async () => {
    githubCopilotStatus.value = {
      status: 'loaded',
      data: {
        account: null,
        sign_in: {
          state: 'failed',
          error: 'This GitHub account has no active Copilot subscription.',
        },
      },
    };

    await act(async () => {
      render(<GitHubCopilotSettings />, host);
    });
    await openBlock();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain(
      'This GitHub account has no active Copilot subscription.',
    );
    expect(buttonNamed('Try again')).toBeDefined();
  });

  it('signs out when clicking Sign out', async () => {
    githubCopilotStatus.value = {
      status: 'loaded',
      data: {
        account: {
          enterprise_domain: null,
          github_login: 'octocat',
          signed_in_at: new Date().toISOString(),
        },
        sign_in: { state: 'idle' },
      },
    };
    signOutOfGitHubCopilot.mockResolvedValue(undefined);
    getGitHubCopilotStatus.mockResolvedValue({ account: null, sign_in: { state: 'idle' } });

    await act(async () => {
      render(<GitHubCopilotSettings />, host);
    });
    await act(async () => {
      buttonNamed('Sign out')!.click();
    });
    expect(signOutOfGitHubCopilot).toHaveBeenCalledTimes(1);
  });
});
