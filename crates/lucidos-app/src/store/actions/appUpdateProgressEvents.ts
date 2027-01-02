import { pageOwned, pageState } from '../workspaceState';
import { listen, APP_UPDATE_PROGRESS_EVENT, type AppUpdateProgress } from '../../utils/tauri';
import { isTauri } from '../../utils/platform';

const receive = pageState<((frame: AppUpdateProgress) => void) | undefined>(undefined);
const pending = pageOwned<AppUpdateProgress[]>([]);
const unlisten = pageState<(() => void) | undefined>(undefined);
const subscribing = pageState(false);
const epoch = pageState(0);

export function setAppUpdateProgressHandler(handler: (frame: AppUpdateProgress) => void): void {
  receive.current = handler;
  for (const frame of pending.splice(0)) handler(frame);
}

export function startAppUpdateProgress(): void {
  if (!isTauri() || unlisten.current || subscribing.current) return;
  subscribing.current = true;
  const started = epoch.current;
  void listen<AppUpdateProgress>(APP_UPDATE_PROGRESS_EVENT, (event) => {
    if (started !== epoch.current) return;
    if (receive.current) receive.current(event.payload);
    else pending.push(event.payload);
  }).then((stop) => {
    if (started !== epoch.current) stop();
    else unlisten.current = stop;
  }).catch((error) => {
    if (started === epoch.current) console.warn('[app-update] progress subscription failed; retried on next mount', error);
  }).finally(() => { if (started === epoch.current) subscribing.current = false; });
}

export function stopAppUpdateProgress(): void {
  epoch.current++;
  subscribing.current = false;
  pending.length = 0;
  unlisten.current?.();
  unlisten.current = undefined;
}
