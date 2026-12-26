import { announceCallEnded, askIosShell, inIosShell, onIosShellMessage } from '../utils/iosShell';
import type { AudioDevice, CallPorts } from './ports';
import { CALL_INTERRUPTED, CallSetupError, NO_MICROPHONE_API } from './refusals';

type OpenAudio = CallPorts['openAudio'];

export function iosShellPorts(ports: CallPorts): CallPorts {
  return {
    ...ports,
    openAudio: (...args) => (inIosShell() ? openInShell(ports, ...args) : ports.openAudio(...args)),
  };
}

async function openInShell(ports: CallPorts, ...args: Parameters<OpenAudio>): Promise<AudioDevice> {
  const [, , onFailure, signal] = args;
  let ended = false;
  let opening = false;
  const stopHearing = onIosShellMessage((message) => {
    if (message.type === 'call-interrupted') onFailure?.(CALL_INTERRUPTED);
  });

  function end(): void {
    if (ended) return;
    ended = true;
    stopHearing();
    signal?.removeEventListener('abort', abandon);
    announceCallEnded();
  }

  function abandon(): void {
    if (!opening) ports.release();
    end();
  }

  signal?.addEventListener('abort', abandon, { once: true });
  try {
    const reply = await askIosShell({ type: 'call-started' });
    signal?.throwIfAborted();
    if (reply.type === 'refused') throw new CallSetupError(NO_MICROPHONE_API);
    opening = true;
    const device = await ports.openAudio(...args);
    signal?.removeEventListener('abort', abandon);
    return {
      ...device,
      close: () => {
        const closed = device.close();
        end();
        return closed;
      },
    };
  } catch (err) {
    end();
    throw err;
  }
}
