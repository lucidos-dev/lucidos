import { REMOTE_GATEWAY } from './basePath';
import { wsEchoUrl } from './socketUrl';
import { closeWithRun, inRun, onRunEnd, runTimeout, whileRun } from '../store/workspaceRun';

const UPGRADE_PROBE_MS = 3_000;
const PROBE_MESSAGE = 'lucidos';

export function probeUpgrade(): Promise<boolean> {
  return inRun(new Promise<boolean>((resolve) => {
    let socket: WebSocket;
    try {
      socket = closeWithRun(new WebSocket(wsEchoUrl()));
    } catch {
      resolve(false);
      return;
    }
    const finish = (carried: boolean): void => {
      clearTimeout(timer);
      stopOnEnd();
      socket.onopen = null;
      socket.onmessage = null;
      socket.onclose = null;
      socket.onerror = null;
      socket.close();
      resolve(carried);
    };
    const timer = runTimeout(() => finish(false), UPGRADE_PROBE_MS);
    const stopOnEnd = onRunEnd(() => finish(false));
    socket.onopen = whileRun(() => socket.send(PROBE_MESSAGE));
    socket.onmessage = whileRun((event: MessageEvent) => finish(event.data === PROBE_MESSAGE));
    socket.onclose = socket.onerror = whileRun(() => finish(false));
  }));
}

export async function blockedRelayGateway(): Promise<string | null> {
  if (!REMOTE_GATEWAY || await probeUpgrade()) return null;
  return REMOTE_GATEWAY;
}

export function relayBlockedText(gateway: string): string {
  return `Live connections can't get through the relay to "${gateway}". Open this workspace on "${gateway}" directly, or update both gateways.`;
}

export class RelayBlockedError extends Error {
  constructor(readonly gateway: string) {
    super(relayBlockedText(gateway));
    this.name = 'RelayBlockedError';
  }
}
