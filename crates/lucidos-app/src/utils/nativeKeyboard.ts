import { nativeKeyboard, nativeKeyboardMoving, viewportIsKeyboardShrunk } from './dom';
import { claimIosKeyboard, inIosShell, onIosShellMessage } from './iosShell';
import { pageState } from '../store/workspaceState';

const stopListening = pageState<(() => void) | null>(null);

export function takeOverKeyboard(): void {
  if (stopListening.current || !inIosShell()) return;
  stopListening.current = onIosShellMessage((message) => {
    if (message.type !== 'keyboard-changed') return;
    nativeKeyboard.value = { coveredPx: message.height, durationMs: message.durationMs };
  });
  claimIosKeyboard();
}

export function ignoresViewportKeyboard(): boolean {
  return nativeKeyboard.peek() !== null;
}

export function keyboardIsUp(): boolean {
  const native = nativeKeyboard.peek();
  if (native) return native.coveredPx > 0;
  const vv = window.visualViewport;
  return !!vv && viewportIsKeyboardShrunk(vv.height, window.innerHeight);
}

export function resetNativeKeyboardForTest(): void {
  stopListening.current?.();
  stopListening.current = null;
  nativeKeyboard.value = null;
  nativeKeyboardMoving.value = false;
}
