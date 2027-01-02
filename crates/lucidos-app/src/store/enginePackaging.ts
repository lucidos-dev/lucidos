import { workspaceSignal } from './workspaceState';
import { isTauri } from '../utils/platform';

export const enginePackaged = workspaceSignal<boolean | null>(() => null);

export function restartRestartsGateway(): boolean {
  return enginePackaged.value === true && isTauri();
}
