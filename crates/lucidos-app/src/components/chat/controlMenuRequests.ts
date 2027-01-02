import { useSignalEffect, type Signal } from '@preact/signals';
import { useRef } from 'preact/hooks';
import type { Loadable } from '../../store/types';
import { workspaceSignal, workspaceState } from '../../store/workspaceState';
import { onRunEnd, whileRun } from '../../store/workspaceRun';

export const codingAgentMenuOpenRequest = workspaceSignal<string | null>(() => null);

export const rungFoldOpenRequest = workspaceSignal<HTMLElement | null>(() => null);

export const codingAgentFoldOpenRequest = workspaceSignal<HTMLElement | null>(() => null);

export const controlMenuCloseRequests = workspaceSignal(() => 0);

export function closeControlMenus(): void {
  controlMenuCloseRequests.value++;
}

export function useControlMenuCloseRequests(open: Signal<boolean>, close: () => void): void {
  const seen = useRef(controlMenuCloseRequests.peek());
  useSignalEffect(() => {
    const requests = controlMenuCloseRequests.value;
    if (requests === seen.current) return;
    seen.current = requests;
    if (open.peek()) close();
  });
}

export const codingAgentCommandsReady = workspaceSignal(() => false);

export const codingAgentMenuLit = workspaceSignal(() => false);

export function commandsTriggerLit(ready: boolean, status: Loadable<unknown>['status'], wasLit: boolean): boolean {
  if (ready) return true;
  return wasLit && (status === 'not-loaded' || status === 'loading');
}

export type ControlMenuKind = 'coding-agent' | 'rung';

export const controlMenuPressed = workspaceSignal<ControlMenuKind | null>(() => null);

const stopWatching = workspaceState<(() => void) | null>(() => null);

function dropControlMenuPress(): void {
  stopWatching.current?.();
  stopWatching.current = null;
  controlMenuPressed.value = null;
}

export function pressControlMenu(kind: ControlMenuKind, button: Element): void {
  const takeBack = controlMenuPressed.peek() === kind;
  dropControlMenuPress();
  if (takeBack) return;
  controlMenuPressed.value = kind;
  const onPress = whileRun((e: PointerEvent) => {
    if (!button.contains(e.target as Node)) dropControlMenuPress();
  });
  document.addEventListener('pointerdown', onPress, true);
  const remove = () => document.removeEventListener('pointerdown', onPress, true);
  const stopOnEnd = onRunEnd(remove);
  stopWatching.current = () => { stopOnEnd(); remove(); };
}

export function takeControlMenuPress(kind: ControlMenuKind): boolean {
  if (controlMenuPressed.peek() !== kind) return false;
  dropControlMenuPress();
  return true;
}
