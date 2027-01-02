import { workspaceState } from '../store/workspaceState';
import { inRun, runTimeout } from '../store/workspaceRun';

const registration = workspaceState<Promise<void> | null>(() => null);
const settled = workspaceState(() => false);

const REGISTRATION_WAIT_MS = 3000;

export function trackDeviceRegistration(attempt: Promise<void>): Promise<void> {
  settled.current = false;
  const tracked = inRun(attempt).finally(() => {
    if (registration.current === tracked) settled.current = true;
  });
  registration.current = tracked;
  return tracked;
}

export function registrationToAwait(url: string, method = 'GET'): Promise<void> | null {
  if (!registration.current || settled.current) return null;
  const verb = method.toUpperCase();
  if (verb === 'GET' || verb === 'HEAD' || url.endsWith('/devices/register')) return null;
  return Promise.race([
    registration.current,
    new Promise<void>((resolve) => runTimeout(resolve, REGISTRATION_WAIT_MS)),
  ]);
}
