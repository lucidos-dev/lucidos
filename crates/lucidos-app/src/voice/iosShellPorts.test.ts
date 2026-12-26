// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installFakeIosShell, type FakeIosShell } from '../utils/__tests__/fakeIosShell';
import { createCallRunner } from './call';
import type { CallState } from './callState';
import { iosShellPorts } from './iosShellPorts';
import type { AudioDevice, CallPorts } from './ports';
import {
  CALL_INTERRUPTED,
  CallSetupError,
  IOS_MICROPHONE_REFUSED,
  NO_MICROPHONE_API,
  UNEXPECTED_SETUP_FAILURE,
  microphoneRefusal,
} from './refusals';

const THREAD = 'thread-1';

let shell: FakeIosShell | null = null;
let log: string[] = [];
let reply: () => unknown = () => ({ type: 'accepted' });

beforeEach(() => {
  log = [];
  reply = () => ({ type: 'accepted' });
});

afterEach(() => {
  shell?.send({ type: 'call-interrupted' });
  shell?.remove();
  shell = null;
  vi.restoreAllMocks();
});

function enterShell(): void {
  shell = installFakeIosShell((message) => {
    log.push(message.type);
    return message.type === 'call-started' ? reply() : { type: 'accepted' };
  });
}

function fakePorts(open: () => Promise<void> = async () => {}): CallPorts {
  return {
    prime: () => log.push('prime'),
    release: () => log.push('release'),
    openAudio: async (): Promise<AudioDevice> => {
      log.push('microphone');
      await open();
      return {
        notes: [],
        play: () => {},
        stopPlayback: () => {},
        isPlaying: () => false,
        playbackGaps: () => ({ count: 0, seconds: 0 }),
        close: async () => {
          log.push('closed');
        },
      };
    },
    mintSocketTicket: async () => 'ticket',
    openSocket: () => {
      log.push('socket');
      return { sendText: () => {}, sendAudio: () => {}, close: () => {} };
    },
    probeUpgrade: async () => true,
  };
}

function runner(ports: CallPorts) {
  const states: CallState[] = [];
  const problems: string[] = [];
  const call = createCallRunner({
    ports: iosShellPorts(ports),
    onState: (state) => states.push(state),
    onProblem: (message) => problems.push(message),
  });
  return { call, problems, last: () => states[states.length - 1] };
}

const count = (entry: string) => log.filter((each) => each === entry).length;

describe('outside the shell', () => {
  it('opens the audio as before and listens for nothing', async () => {
    const listen = vi.spyOn(window, 'addEventListener');
    const ports = fakePorts();
    const opened = vi.spyOn(ports, 'openAudio');
    const onFrame = () => {};
    const { signal } = new AbortController();
    await iosShellPorts(ports).openAudio(onFrame, 'desk-mic', undefined, signal);
    expect(opened).toHaveBeenCalledWith(onFrame, 'desk-mic', undefined, signal);
    expect(listen).not.toHaveBeenCalled();
    expect(log).toEqual(['microphone']);
  });
});

it('names the iPhone setting for a refused microphone, in the shell only', () => {
  const refused = new DOMException('denied', 'NotAllowedError');
  expect(microphoneRefusal(refused)).not.toBe(IOS_MICROPHONE_REFUSED);
  enterShell();
  expect(microphoneRefusal(refused)).toBe(IOS_MICROPHONE_REFUSED);
});

describe('a call in the shell', () => {
  beforeEach(enterShell);

  it('tells the shell before it opens the microphone, and again when it ends', async () => {
    const { call } = runner(fakePorts());
    call.press(THREAD);
    await vi.waitFor(() => expect(log).toContain('socket'));
    expect(log).toEqual(['prime', 'call-started', 'microphone', 'socket']);
    call.leave();
    call.press(THREAD);
    await vi.waitFor(() => expect(count('call-ended')).toBe(1));
  });

  it('waits for the answer before it opens the microphone', async () => {
    let answer: (value: unknown) => void = () => {};
    reply = () => new Promise((resolve) => { answer = resolve; });
    const { call } = runner(fakePorts());
    call.press(THREAD);
    await vi.waitFor(() => expect(log).toContain('call-started'));
    expect(log).not.toContain('microphone');
    answer({ type: 'accepted' });
    await vi.waitFor(() => expect(log).toContain('microphone'));
  });

  it('opens no microphone when the shell refuses', async () => {
    reply = () => ({ type: 'refused' });
    const { call, last } = runner(fakePorts());
    call.press(THREAD);
    await vi.waitFor(() => expect(last()?.note).toBe(NO_MICROPHONE_API));
    expect(log).not.toContain('microphone');
    expect(log).toContain('release');
  });

  it('says that setup failed when the shell cannot answer', async () => {
    reply = () => Promise.reject(new Error('gone'));
    const { call, last } = runner(fakePorts());
    call.press(THREAD);
    await vi.waitFor(() => expect(last()?.note).toBe(UNEXPECTED_SETUP_FAILURE));
    expect(log).not.toContain('microphone');
  });

  it('ends the call in the shell when the microphone does not open', async () => {
    const { call, last } = runner(fakePorts(() => Promise.reject(new CallSetupError('No microphone.'))));
    call.press(THREAD);
    await vi.waitFor(() => expect(last()?.note).toBe('No microphone.'));
    expect(count('call-ended')).toBe(1);
  });

  it('ends an interrupted call and says why, once', async () => {
    const { call, last } = runner(fakePorts());
    call.press(THREAD);
    await vi.waitFor(() => expect(log).toContain('socket'));
    shell?.send({ type: 'call-interrupted' });
    expect(last()).toMatchObject({ phase: 'idle', note: CALL_INTERRUPTED });
    shell?.send({ type: 'call-interrupted' });
    expect(count('closed')).toBe(1);
    expect(count('call-ended')).toBe(1);
  });

  it('hears an interruption that comes before the microphone opens', async () => {
    const { call, last } = runner(fakePorts(() => new Promise(() => {})));
    call.press(THREAD);
    await vi.waitFor(() => expect(log).toContain('microphone'));
    shell?.send({ type: 'call-interrupted' });
    expect(last()).toMatchObject({ phase: 'idle', note: CALL_INTERRUPTED });
    expect(count('call-ended')).toBe(1);
  });

  it('lets go of the shell and the primed audio when cancelled while asking', async () => {
    reply = () => new Promise(() => {});
    const abort = new AbortController();
    void iosShellPorts(fakePorts()).openAudio(() => {}, null, undefined, abort.signal).catch(() => {});
    await vi.waitFor(() => expect(log).toEqual(['call-started']));
    abort.abort();
    expect(log).toEqual(['call-started', 'release', 'call-ended']);
  });

  it('never ends the next call with the end of the one before', async () => {
    let finish: () => void = () => {};
    const ports = iosShellPorts(fakePorts(() => new Promise((resolve) => { finish = resolve; })));
    const abort = new AbortController();
    const first = ports.openAudio(() => {}, null, undefined, abort.signal);
    await vi.waitFor(() => expect(count('microphone')).toBe(1));
    const finishFirst = finish;
    abort.abort();
    void ports.openAudio(() => {}, null);
    await vi.waitFor(() => expect(count('microphone')).toBe(2));
    finishFirst();
    await (await first).close();
    expect(log.filter((each) => each.startsWith('call-'))).toEqual(['call-started', 'call-ended', 'call-started']);
  });
});
