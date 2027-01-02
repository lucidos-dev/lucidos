import { API, json, mutatingFetch, throwIfNotOk } from './_core';

export type GitHubCopilotSignInState =
  | { state: 'idle' }
  | {
    state: 'pending';
    enterprise_domain?: string | null;
    user_code: string;
    verification_uri: string;
    expires_at: string;
    interval_secs: number;
  }
  | {
    state: 'failed';
    enterprise_domain?: string | null;
    error: string;
  };

export interface GitHubCopilotAccountInfo {
  enterprise_domain: string | null;
  github_login: string | null;
  signed_in_at: string;
}

export interface GitHubCopilotStatus {
  account: GitHubCopilotAccountInfo | null;
  unusable_account?: string;
  sign_in: GitHubCopilotSignInState;
}

const githubCopilotUrl = (path = '') => `${API}/providers/github-copilot${path}`;

export function getGitHubCopilotStatus(): Promise<GitHubCopilotStatus> {
  return json<GitHubCopilotStatus>(githubCopilotUrl('/status'));
}

export async function startGitHubCopilotDeviceSignIn(domain?: string): Promise<GitHubCopilotSignInState> {
  const trimmed = domain?.trim();
  const resp = await mutatingFetch(githubCopilotUrl('/device/start'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(trimmed ? { domain: trimmed } : {}),
  });
  await throwIfNotOk(resp);
  return resp.json() as Promise<GitHubCopilotSignInState>;
}

export async function pollGitHubCopilotDeviceSignIn(): Promise<GitHubCopilotStatus> {
  const resp = await mutatingFetch(githubCopilotUrl('/device/poll'), { method: 'POST' });
  await throwIfNotOk(resp);
  return resp.json() as Promise<GitHubCopilotStatus>;
}

export async function signOutOfGitHubCopilot(): Promise<void> {
  const resp = await mutatingFetch(githubCopilotUrl('/sign-out'), { method: 'POST' });
  await throwIfNotOk(resp);
}
