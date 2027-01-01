import names from '../../../../../ios/bridge-fixtures/names.json';

type Wire = { type: string; [field: string]: unknown };

export interface FakeIosShell {
  posted: Wire[];
  send(message: Wire): void;
  remove(): void;
}

export function installFakeIosShell(
  answer: (message: Wire) => unknown = () => ({ type: 'accepted' }),
): FakeIosShell {
  const posted: Wire[] = [];
  const host = window as unknown as { webkit?: unknown };
  host.webkit = {
    messageHandlers: {
      [names.handler]: {
        postMessage: async (message: Wire) => {
          posted.push(message);
          return answer(message);
        },
      },
    },
  };
  return {
    posted,
    send: (message) => {
      window.dispatchEvent(new CustomEvent(names.event, { detail: message }));
    },
    remove: () => {
      delete host.webkit;
    },
  };
}

export function keyboardChanged(height: number, durationMs = 0): Wire {
  return { type: 'keyboard-changed', height, duration_ms: durationMs };
}
