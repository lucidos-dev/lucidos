import { describe, it, expect, vi } from 'vitest';
import { ApiError } from '../api/client';
import { browserPorts, playbackWatch, ReplyPlayback } from './ports';
import { CallSetupError, NO_ROUTE_FOR_A_CALL, setupRefusal } from './refusals';

let answer: (threadId: string) => Promise<string> = () => Promise.resolve('');
vi.mock('../api/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api/client')>();
  return { ...actual, mintSocketTicket: (threadId: string) => answer(threadId) };
});

async function refusal(): Promise<string> {
  try {
    await browserPorts.mintSocketTicket('thread-1');
  } catch (err) {
    return setupRefusal(err);
  }
  throw new Error('the mint did not refuse');
}

describe('the ticket mint', () => {
  it('hands back the ticket for the thread asked about', async () => {
    answer = (threadId) => Promise.resolve(`t-${threadId}`);
    await expect(browserPorts.mintSocketTicket('thread-1')).resolves.toBe('t-thread-1');
  });

  it('shows an engine refusal as the engine wrote it', async () => {
    const reason = 'This thread is already on a call.';
    answer = () => Promise.reject(new ApiError(409, reason));
    await expect(browserPorts.mintSocketTicket('thread-1')).rejects.toBeInstanceOf(CallSetupError);
    expect(await refusal()).toBe(reason);
  });

  it('names the route when the engine cannot be reached', async () => {
    answer = () => Promise.reject(new TypeError('Failed to fetch'));
    expect(await refusal()).toBe(NO_ROUTE_FOR_A_CALL);
  });
});

it('tries to resume a stalled playback clock once and surfaces persistent failure', async () => {
  vi.useFakeTimers();
  try {
    const context = { currentTime: 0, state: 'interrupted', resume: vi.fn().mockResolvedValue(undefined) };
    const failed = vi.fn();
    const watch = playbackWatch(context, failed);
    watch.start();
    await vi.advanceTimersByTimeAsync(3000);
    expect(context.resume).toHaveBeenCalledOnce();
    expect(failed).toHaveBeenCalledOnce();
    watch.stop();
  } finally {
    vi.useRealTimers();
  }
});

it('counts only rendered audio before a cut, even across a playback gap', () => {
  const clock = new ReplyPlayback();
  clock.schedule(1, 1, 0.5);
  clock.schedule(1, 2, 0.5);
  clock.schedule(2, 2.5, 1);
  expect(clock.stop(2.25)).toEqual([{ reply: 1, played_ms: 750 }, { reply: 2, played_ms: 0 }]);
  expect(clock.stop(3)).toEqual([]);
});

vi.mock('../utils/socketProbe', () => ({
  blockedRelayGateway: async () => 'slow-peer',
  relayBlockedText: () => 'slow peer',
  probeUpgrade: async () => false,
}));

it.each(['microphone', 'audio worklet', 'audio playback'])('releases capture when canceled during %s', async stalled => {
  const close = vi.fn(async () => {});
  const stop = vi.fn();
  const controller = new AbortController();
  let resume!: () => void;
  const wait = new Promise<void>(resolve => { resume = resolve; });
  let stage = 'microphone';
  const ask = vi.fn(async () => {
    if (stalled === 'microphone') await wait;
    return { getTracks: () => [{ stop }] };
  });
  class Context {
    sampleRate = 24000;
    close = close;
    audioWorklet = { addModule: async () => { if (stalled === 'audio worklet') await wait; } };
    resume = async () => { await wait; };
  }
  vi.stubGlobal('navigator', { mediaDevices: { getUserMedia: ask } });
  vi.stubGlobal('window', { AudioContext: Context });
  try {
    const device = browserPorts.openAudio(() => {}, 'selected', undefined, controller.signal, step => { stage = step; });
    await vi.waitFor(() => expect(stage).toBe(stalled));
    controller.abort();
    expect(close).toHaveBeenCalledOnce();
    if (stalled !== 'microphone') expect(stop).toHaveBeenCalledOnce();
    resume();
    await expect(device).rejects.toBeInstanceOf(CallSetupError);
    expect(stop).toHaveBeenCalledOnce();
    expect(ask).toHaveBeenCalledOnce();
  } finally {
    vi.unstubAllGlobals();
  }
});
