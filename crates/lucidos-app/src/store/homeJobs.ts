import { homeWorkspaceIsBound } from '../utils/basePath';
import { pageOwned } from './workspaceState';

const waiting = pageOwned(new Map<string, () => void>());

export function whenHomeIsBound(name: string, job: () => void): void {
  if (homeWorkspaceIsBound()) job();
  else waiting.set(name, job);
}

export function runWaitingHomeJobs(): void {
  if (!homeWorkspaceIsBound()) return;
  const jobs = [...waiting.values()];
  waiting.clear();
  for (const job of jobs) job();
}
