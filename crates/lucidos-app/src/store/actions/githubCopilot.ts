import { workspaceSignal, workspaceState } from '../workspaceState';
import {
  getGitHubCopilotStatus,
  pollGitHubCopilotDeviceSignIn,
  signOutOfGitHubCopilot,
  startGitHubCopilotDeviceSignIn,
  type GitHubCopilotStatus,
} from '../../api/client';
import { showToast } from '../store';
import { failedIfFresh, setLoadingIfFresh, type Loadable } from '../types';
import { errorDetail } from '../../utils/errorDetail';

export const githubCopilotStatus = workspaceSignal<Loadable<GitHubCopilotStatus>>(() => ({ status: 'not-loaded' }));

const loadSeq = workspaceState(() => 0);

export async function loadGitHubCopilotStatus(): Promise<void> {
  const seq = ++loadSeq.current;
  setLoadingIfFresh(githubCopilotStatus);
  try {
    const status = await getGitHubCopilotStatus();
    if (seq !== loadSeq.current) return;
    githubCopilotStatus.value = { status: 'loaded', data: status };
  } catch (e) {
    if (seq !== loadSeq.current) return;
    githubCopilotStatus.value = failedIfFresh(githubCopilotStatus.value, e);
  }
}

export function refreshGitHubCopilotStatusIfLoaded(): void {
  if (githubCopilotStatus.value.status !== 'not-loaded') void loadGitHubCopilotStatus();
}

export async function submitGitHubCopilotDeviceStart(domain?: string): Promise<void> {
  try {
    await startGitHubCopilotDeviceSignIn(domain);
  } catch (e) {
    showToast(`Could not start GitHub Copilot sign-in: ${errorDetail(e)}`, 'error');
  }
  await loadGitHubCopilotStatus();
}

export async function pollGitHubCopilotOnce(): Promise<GitHubCopilotStatus | null> {
  const seq = ++loadSeq.current;
  try {
    const status = await pollGitHubCopilotDeviceSignIn();
    if (seq === loadSeq.current) {
      githubCopilotStatus.value = { status: 'loaded', data: status };
    }
    return status;
  } catch {
    return null;
  }
}

export async function submitGitHubCopilotSignOut(): Promise<void> {
  try {
    await signOutOfGitHubCopilot();
  } catch (e) {
    showToast(`Could not sign out of GitHub Copilot: ${errorDetail(e)}`, 'error');
  }
  await loadGitHubCopilotStatus();
}
