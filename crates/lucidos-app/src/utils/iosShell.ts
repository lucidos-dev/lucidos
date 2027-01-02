import { errorDetail } from './errorDetail';
import { isPairingSecret } from './pairingCodeSeed';
import { pageOwned, pageState } from '../store/workspaceState';

export const IOS_SHELL_HANDLER = 'lucidosShell';
export const IOS_SHELL_EVENT = 'lucidos-shell';
export const IOS_SHELL_PROTOCOL = 1;

export type PageMessage =
  | { type: 'page-ready' }
  | { type: 'pairing-secret-requested' }
  | { type: 'keyboard-owned' }
  | { type: 'change-server-shown'; shown: boolean }
  | { type: 'change-server-requested' }
  | { type: 'call-started' }
  | { type: 'call-ended' };

export type ShellReply =
  | { type: 'shell-ready'; server: string }
  | { type: 'pairing-secret'; secret: string | null }
  | { type: 'accepted' }
  | { type: 'refused' }
  | { type: 'unknown-message' }
  | { type: 'unknown' };

export type ShellMessage =
  | { type: 'keyboard-changed'; height: number; durationMs: number }
  | { type: 'call-interrupted' }
  | { type: 'unknown' };

interface ShellHandler {
  postMessage(message: unknown): Promise<unknown>;
}

type WebKitWindow = Window & {
  webkit?: { messageHandlers?: Record<string, ShellHandler | undefined> };
};

export function encodePageMessage(message: PageMessage): Record<string, unknown> {
  return message.type === 'page-ready' ? { ...message, protocol: IOS_SHELL_PROTOCOL } : { ...message };
}

function fieldsOf(wire: unknown): Record<string, unknown> {
  return typeof wire === 'object' && wire !== null ? (wire as Record<string, unknown>) : {};
}

function isMeasure(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0;
}

export function decodeShellReply(wire: unknown): ShellReply {
  const { type, server, secret } = fieldsOf(wire);
  switch (type) {
    case 'shell-ready':
      return typeof server === 'string' ? { type, server } : { type: 'unknown' };
    case 'pairing-secret':
      return typeof secret === 'string' || secret === null ? { type, secret } : { type: 'unknown' };
    case 'accepted':
    case 'refused':
    case 'unknown-message':
      return { type };
    default:
      return { type: 'unknown' };
  }
}

export function decodeShellMessage(wire: unknown): ShellMessage {
  const { type, height, duration_ms: durationMs } = fieldsOf(wire);
  switch (type) {
    case 'keyboard-changed':
      return isMeasure(height) && isMeasure(durationMs) ? { type, height, durationMs } : { type: 'unknown' };
    case 'call-interrupted':
      return { type };
    default:
      return { type: 'unknown' };
  }
}

function shellHandler(): ShellHandler | null {
  if (typeof window === 'undefined' || window.top !== window) return null;
  return (window as WebKitWindow).webkit?.messageHandlers?.[IOS_SHELL_HANDLER] ?? null;
}

export function inIosShell(): boolean {
  return shellHandler() !== null;
}

export async function askIosShell(message: PageMessage): Promise<ShellReply> {
  const handler = shellHandler();
  if (!handler) return { type: 'unknown' };
  return decodeShellReply(await handler.postMessage(encodePageMessage(message)));
}

function tellIosShell(message: PageMessage): void {
  askIosShell(message).catch((err: unknown) => {
    // BEST-EFFORT: no tap waits on this, and the native strip keeps Change server.
    console.warn(`The iOS shell did not take ${message.type}: ${errorDetail(err)}`);
  });
}

export function onIosShellMessage(hear: (message: ShellMessage) => void): () => void {
  if (!inIosShell()) return () => {};
  const listener = (e: Event) => {
    const message = decodeShellMessage((e as CustomEvent<unknown>).detail);
    if (message.type !== 'unknown') hear(message);
  };
  window.addEventListener(IOS_SHELL_EVENT, listener);
  return () => window.removeEventListener(IOS_SHELL_EVENT, listener);
}

const standing = pageOwned(new Map<PageMessage['type'], PageMessage>());

function repeatStandingAnnouncements(e: PageTransitionEvent): void {
  if (e.persisted) standing.forEach(tellIosShell);
}

function announce(message: PageMessage): void {
  if (!inIosShell()) return;
  if (standing.size === 0) window.addEventListener('pageshow', repeatStandingAnnouncements);
  standing.set(message.type, message);
  tellIosShell(message);
}

export function announcePageReady(): void {
  announce({ type: 'page-ready' });
}

export function claimIosKeyboard(): void {
  announce({ type: 'keyboard-owned' });
}

export function announceChangeServerControl(): () => void {
  announce({ type: 'change-server-shown', shown: true });
  return () => announce({ type: 'change-server-shown', shown: false });
}

export function announceCallEnded(): void {
  tellIosShell({ type: 'call-ended' });
}

const pairingSecretAsked = pageState(false);

export async function takeIosShellPairingSecret(): Promise<string | null> {
  if (pairingSecretAsked.current || !inIosShell()) return null;
  pairingSecretAsked.current = true;
  try {
    const reply = await askIosShell({ type: 'pairing-secret-requested' });
    return reply.type === 'pairing-secret' && reply.secret !== null && isPairingSecret(reply.secret)
      ? reply.secret
      : null;
  } catch (err) {
    // BEST-EFFORT: the pairing form shows instead, and a new scan retries.
    console.warn(`The iOS shell gave no pairing secret: ${errorDetail(err)}`);
    return null;
  }
}

export async function requestChangeServer(): Promise<boolean> {
  return (await askIosShell({ type: 'change-server-requested' })).type === 'accepted';
}

export function resetIosShellForTest(): void {
  pairingSecretAsked.current = false;
  standing.clear();
  window.removeEventListener('pageshow', repeatStandingAnnouncements);
}
