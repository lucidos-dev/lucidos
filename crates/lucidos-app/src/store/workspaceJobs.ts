import { pageOwned, pageState } from './workspaceState';

type Job = () => () => void;

const jobs = pageOwned(new Map<Job, (() => void) | null>());
const running = pageState(false);

export function workspaceJob(start: Job): () => void {
  jobs.set(start, running.current ? start() : null);
  return () => {
    jobs.get(start)?.();
    jobs.delete(start);
  };
}

export function startWorkspaceJobs(): void {
  running.current = true;
  for (const [start, stop] of jobs) if (stop === null) jobs.set(start, start());
}

export function stopWorkspaceJobs(): void {
  running.current = false;
  for (const [start, stop] of jobs) {
    stop?.();
    jobs.set(start, null);
  }
}
