import { describe, it, expect, vi } from 'vitest';
import { ApiError } from '../api/client';
import { browserPorts, chunkSpeechBounds, playbackWatch, ReplyPlayback } from './ports';
import { CallSetupError, NO_ROUTE_FOR_A_CALL, setupRefusal } from './refusals';
import { SAMPLE_RATE_HZ } from './pcm';
import { PLAYBACK_LEAD_MAX_SECONDS, PLAYBACK_LEAD_SECONDS } from './schedule';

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

it('resolves caption offsets against rescheduled chunks after a delivery stall', () => {
  const clock = new ReplyPlayback();
  const first = clock.schedule(1, 10.2, 0.25, true);
  expect(clock.at(1, 0, 10.0)).toBeCloseTo(10.2);
  first.done();
  expect(clock.at(1, 0.25, 10.95)).toBeUndefined();
  clock.schedule(1, 11.55, 0.25, true);
  expect(clock.at(1, 0.25, 10.95)).toBeCloseTo(11.55);
  expect(clock.at(1, 0.4, 10.95)).toBeCloseTo(11.7);
});

it('hands off pre-boundary Live audio after an idle gap without splitting a captioned mid-reply pause', () => {
  const live = new ReplyPlayback();
  live.schedule(1, 10.2, 0.25, true).done();
  live.schedule(1, 10.45, 0.8, false).done();
  const opening = live.schedule(1, 11.25, 0.25, true);
  expect(live.handOff(1, 2, 0.7, 0)).toBe(true);
  expect(live.origin(2)).toBeCloseTo(11.25);
  expect(live.at(2, 0, 11.1)).toBeCloseTo(11.25);
  expect(live.endsAt(1)).toBeUndefined();
  expect(live.endsAt(2)).toBeCloseTo(11.5);
  expect(opening.reply()).toBe(2);

  const midReplyPause = new ReplyPlayback();
  midReplyPause.schedule(1, 10.2, 0.25, true).done();
  midReplyPause.schedule(1, 10.45, 0.8, false).done();
  midReplyPause.schedule(1, 11.25, 0.25, true);
  expect(midReplyPause.handOff(1, 2, 0.7, 1.05)).toBe(false);
  expect(midReplyPause.origin(2)).toBeUndefined();
});

it('hands off pre-boundary Live audio when speech and silence share PCM chunks', () => {
  const mixedEnd = new Float32Array(SAMPLE_RATE_HZ * 0.2);
  mixedEnd.fill(0.2, 0, SAMPLE_RATE_HZ * 0.05);
  const endBounds = chunkSpeechBounds(mixedEnd);
  expect(endBounds.speech).toBe(true);
  expect(endBounds.leadingSilence).toBeCloseTo(0);
  expect(endBounds.trailingSilence).toBeCloseTo(0.15);

  const mixedStart = new Float32Array(SAMPLE_RATE_HZ * 0.2);
  mixedStart.fill(0.2, SAMPLE_RATE_HZ * 0.1, SAMPLE_RATE_HZ * 0.2);
  const startBounds = chunkSpeechBounds(mixedStart);
  expect(startBounds.speech).toBe(true);
  expect(startBounds.leadingSilence).toBeCloseTo(0.1);
  expect(startBounds.trailingSilence).toBeCloseTo(0);

  const clock = new ReplyPlayback();
  clock.schedule(1, 10.0, 0.2, endBounds.speech, endBounds.leadingSilence, endBounds.trailingSilence).done();
  clock.schedule(1, 10.2, 0.5, false).done();
  const opening = clock.schedule(
    1,
    10.7,
    0.2,
    startBounds.speech,
    startBounds.leadingSilence,
    startBounds.trailingSilence,
  );
  expect(clock.handOff(1, 2, 0.7, 0)).toBe(true);
  expect(opening.reply()).toBe(2);
  expect(clock.origin(2)).toBeCloseTo(10.8);
  expect(clock.at(2, 0, 10.6)).toBeCloseTo(10.8);
  expect(clock.endsAt(2)).toBeCloseTo(10.9);
});

it('matches server whole-chunk silence on a brief quiet breath and preserves handoff accounting', () => {
  const quietBreath = new Float32Array(SAMPLE_RATE_HZ * 0.2);
  quietBreath.fill(0.002, 0, SAMPLE_RATE_HZ * 0.01);
  expect(chunkSpeechBounds(quietBreath).speech).toBe(false);

  const mixedEnd = new Float32Array(SAMPLE_RATE_HZ * 0.2);
  mixedEnd.fill(0.2, 0, Math.round(SAMPLE_RATE_HZ * 0.055));
  const mixedStart = new Float32Array(SAMPLE_RATE_HZ * 0.2);
  mixedStart.fill(0.2, Math.round(SAMPLE_RATE_HZ * 0.055), mixedStart.length);
  const endBounds = chunkSpeechBounds(mixedEnd);
  const startBounds = chunkSpeechBounds(mixedStart);

  const clock = new ReplyPlayback();
  clock.schedule(1, 10.0, 0.2, endBounds.speech, endBounds.leadingSilence, endBounds.trailingSilence);
  clock.schedule(1, 10.2, 0.5, false);
  clock.schedule(1, 10.7, 0.2, startBounds.speech, startBounds.leadingSilence, startBounds.trailingSilence);
  expect(clock.handOff(1, 2, 0.7, 0)).toBe(true);
  expect(clock.stop(10.05)).toEqual([{ reply: 1, played_ms: 50 }, { reply: 2, played_ms: 0 }]);
});

function connectable() {
  return { connect() {}, disconnect() {} };
}

class BufferSource {
  onended: (() => void) | null = null;
  start = vi.fn();
  stop = vi.fn();
  connect() {}
  disconnect() {}
}

class PlaybackContext {
  currentTime = 10;
  sampleRate = SAMPLE_RATE_HZ;
  destination = {};
  audioWorklet = { addModule: async () => {} };
  nodes: BufferSource[] = [];
  resume = async () => {};
  close = async () => {};
  createMediaStreamSource = connectable;
  createBuffer = () => ({ copyToChannel() {} });
  createGain = () => ({
    ...connectable(),
    gain: { value: 1, cancelScheduledValues() {}, setValueAtTime() {}, linearRampToValueAtTime() {} },
  });
  createBufferSource() {
    const node = new BufferSource();
    this.nodes.push(node);
    return node;
  }
}

async function withPlayback(run: (device: Awaited<ReturnType<typeof browserPorts.openAudio>>, context: PlaybackContext) => void) {
  const context = new PlaybackContext();
  vi.stubGlobal('window', { AudioContext: class { constructor() { return context; } } });
  vi.stubGlobal('navigator', { mediaDevices: { getUserMedia: async () => ({ getTracks: () => [] }) } });
  vi.stubGlobal('AudioWorkletNode', class {
    port = { onmessage: null };
    connect() {}
    disconnect() {}
  });
  try {
    const device = await browserPorts.openAudio(() => {}, null);
    try {
      run(device, context);
    } finally {
      await device.close();
    }
  } finally {
    vi.unstubAllGlobals();
  }
}

function pcm(seconds: number, amplitude = 0): ArrayBuffer {
  return new Int16Array(seconds * SAMPLE_RATE_HZ).fill(amplitude).buffer;
}

it('sheds leading silence without moving the playback origin or losing its cut offset', async () => {
  await withPlayback((device, context) => {
    const changed = vi.fn();
    device.captionClock?.subscribe(changed);
    device.play(pcm(2), 1);
    expect(context.nodes).toHaveLength(0);
    device.play(pcm(1, 2_000), 1);
    expect(context.nodes[0].start).toHaveBeenCalledWith(10 + PLAYBACK_LEAD_SECONDS);
    expect(device.captionClock?.origin(1)).toBe(10 + PLAYBACK_LEAD_SECONDS);
    expect(changed).toHaveBeenCalledWith(1);
    context.currentTime = 10 + PLAYBACK_LEAD_SECONDS + 0.5;
    expect(device.stopPlayback()).toEqual([{ reply: 1, played_ms: 2_500 }]);
    expect(device.captionClock?.origin(1)).toBeUndefined();
  });
});

it('keeps a started reply’s pause when audible audio has ended and silence arrives late', async () => {
  await withPlayback((device, context) => {
    device.play(pcm(0.25, 2_000), 1);
    context.currentTime = 10.5;
    context.nodes[0].onended?.();
    device.play(pcm(0.5), 1);
    expect(device.isPlaying()).toBe(false);
    expect(device.captionClock?.endsAt(1)).toBeCloseTo(11.2);
    device.play(pcm(0.25, 2_000), 1);
    expect(context.nodes[2].start.mock.calls[0][0]).toBeCloseTo(11.2);
    expect(device.playbackGaps().count).toBe(0);
  });
});

it('does not grow the lead when speech after known silence lands before the turn boundary', async () => {
  await withPlayback((device, context) => {
    device.play(pcm(0.25, 2_000), 1);
    device.play(pcm(0.25), 1);
    context.currentTime = 11;
    context.nodes.forEach(node => node.onended?.());
    device.play(pcm(0.25, 2_000), 1);
    expect(context.nodes[2].start).toHaveBeenCalledWith(11 + PLAYBACK_LEAD_SECONDS);
    device.play(pcm(0.25, 2_000), 2);
    expect(device.captionClock?.origin(2)).toBeCloseTo(11.45);
    expect(device.playbackGaps().count).toBe(0);
  });
});

it('clears a drained reply’s silent tail rather than making the next reply wait for it', async () => {
  await withPlayback((device, context) => {
    device.play(pcm(0.25, 2_000), 1);
    device.play(pcm(2), 1);
    context.currentTime = 10.5;
    context.nodes[0].onended?.();
    const changed = vi.fn();
    device.captionClock?.subscribe(changed);
    device.play(pcm(2), 2);
    device.play(pcm(0.25, 2_000), 2);
    expect(context.nodes).toHaveLength(3);
    expect(context.nodes[1].stop).toHaveBeenCalledWith(10.5);
    expect(device.captionClock?.endsAt(1)).toBeUndefined();
    expect(changed.mock.calls).toEqual([[1], [2]]);
    expect(context.nodes[2].start).toHaveBeenCalledWith(10.5 + PLAYBACK_LEAD_SECONDS);
  });
});

it.each([true, false])('grows playback lead only for a genuine stall (same reply: %s)', async sameReply => {
  await withPlayback((device, context) => {
    device.play(pcm(0.25, 2_000), 1);
    context.currentTime = 10.95;
    context.nodes[0].onended?.();
    device.play(pcm(0.25, 2_000), sameReply ? 1 : 2);
    expect(context.nodes[1].start).toHaveBeenCalledWith(
      context.currentTime + (sameReply ? PLAYBACK_LEAD_MAX_SECONDS : PLAYBACK_LEAD_SECONDS),
    );
    expect(device.playbackGaps().count).toBe(sameReply ? 1 : 0);
  });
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
