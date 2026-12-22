import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { SPEECH_GATE_DEFAULTS } from './speechGate';
import { observeSourceGeneration } from '../utils/restoreSourceGeneration';
import {
  CAPTURE_FRAME_MS,
  CUT_LOUD_FRAMES,
  ONSET_RUNS_HELD,
  PENDING_CUT_FRAMES_MAX,
  PREROLL_FRAMES_MAX,
  type CallRunner,
  createCallRunner,
} from './call';
import {
  BARGE_IN_QUIET_MS,
  LANDING_BOUND_MS,
  WORDS_BOUND_MS,
  type CallState,
} from './callState';
import { CAPTURE_FRAME_SAMPLES, floatToPcm16 } from './pcm';
import { ReplyPlayback, type AudioDevice, type CallPorts, type CaptionClock, type PlaybackGaps, type SocketHandlers } from './ports';
import { PLAYBACK_LEAD_MAX_SECONDS, PLAYBACK_LEAD_SECONDS } from './schedule';
import {
  CALL_REFUSED,
  CallSetupError,
  UNEXPECTED_SETUP_FAILURE,
  NO_ROUTE_FOR_A_CALL,
} from './refusals';

const THREAD = 'thread-1';

const GAVE_UP_THE_FLOOR = Math.ceil(BARGE_IN_QUIET_MS / CAPTURE_FRAME_MS);

interface Harness {
  runner: CallRunner;
  ports: CallPorts;
  states: CallState[];
  problems: string[];
  last(): CallState;
  devices: FakeDevice[];
  sockets: FakeSocket[];
  socket(): FakeSocket;
  device(): FakeDevice;
  askedFor: (string | null)[];
  pair(mic: Float32Array, speaker: Float32Array): void;
  capture(rms: number, frames?: number): void;
  speak(frames?: number): void;
  hush(frames?: number): void;
  releases(): number;
  releaseAudio(): Promise<void>;
  armSlowAudio(): void;
  armAudioFailure(error: unknown): void;
  armCloseFailure(error: unknown): void;
  armSocketFailure(error: unknown): void;
  armMintFailure(error: unknown): void;
  armSlowMint(): void;
  releaseMint(): Promise<void>;
  minted: string[];
  armBlockedUpgrade(): void;
  armProbeFailure(error: unknown): void;
  settleProbe(): Promise<void>;
}

class FakeCaptionClock implements CaptionClock {
  private playback = new ReplyPlayback();
  private active = new Map<number, (() => void)[]>();
  private lastEnd = 0;
  private listeners = new Set<(reply: number) => void>();
  private epoch = Date.now();
  frozenAt?: number;

  now = () => this.frozenAt ?? (Date.now() - this.epoch) / 1_000;
  origin = (reply: number) => this.playback.origin(reply);
  at = (reply: number, offsetSeconds: number) => this.playback.at(reply, offsetSeconds, this.now());
  endsAt = (reply: number) => this.playback.endsAt(reply);
  handOff = (from: number, to: number, splitAfterSeconds: number, lastCaptionOffsetSeconds?: number) => {
    const moved = this.playback.handOff(from, to, splitAfterSeconds, lastCaptionOffsetSeconds);
    if (moved) {
      for (const changed of this.listeners) changed(from);
      for (const changed of this.listeners) changed(to);
    }
    return moved;
  };
  subscribe(changed: (reply: number) => void) {
    this.listeners.add(changed);
    return () => { this.listeners.delete(changed); };
  }
  queue(reply: number, seconds = 0.5, lead = PLAYBACK_LEAD_SECONDS, speech = true) {
    const start = Math.max(this.now() + lead, this.lastEnd);
    const handle = this.playback.schedule(reply, start, seconds, speech);
    this.lastEnd = start + seconds;
    const list = this.active.get(reply) ?? [];
    list.push(handle.done);
    this.active.set(reply, list);
    for (const changed of this.listeners) changed(reply);
  }
  drain(reply: number) {
    for (const done of this.active.get(reply) ?? []) done();
    this.active.delete(reply);
    for (const changed of this.listeners) changed(reply);
  }
  stop() {
    return this.playback.stop(this.now());
  }
}

class FakeDevice implements AudioDevice {
  played: ArrayBuffer[] = [];
  stops = 0;
  closes = 0;
  closeError: unknown = null;
  note: string | null = null;

  playing = false;

  lastReply?: number;

  constructor(readonly captionClock?: FakeCaptionClock) {}

  play(pcm: ArrayBuffer, reply: number): void {
    this.lastReply = reply;
    this.played.push(pcm);
    this.captionClock?.queue(reply);
  }

  stopPlayback(): void {
    this.stops++;
  }

  isPlaying(reply?: number): boolean {
    return this.playing && (reply === undefined || reply === this.lastReply);
  }

  playbackGaps(): PlaybackGaps {
    return { count: 0, seconds: 0 };
  }

  close(): Promise<void> {
    this.closes++;
    return this.closeError ? Promise.reject(this.closeError) : Promise.resolve();
  }
}

class FakeSocket {
  texts: string[] = [];
  audio: ArrayBuffer[] = [];
  closes = 0;
  forgotten = false;

  constructor(
    readonly threadId: string,
    readonly ticket: string,
    readonly handlers: SocketHandlers,
  ) {}

  wire: string[] = [];

  sendText(text: string): void {
    this.texts.push(text);
    this.wire.push(JSON.parse(text).type as string);
  }

  sendAudio(pcm: ArrayBuffer): void {
    this.audio.push(pcm);
    this.wire.push('audio');
  }

  close(): void {
    this.closes++;
    this.forgotten = true;
  }

  say(frame: object): void {
    if (!this.forgotten) this.handlers.onText(JSON.stringify(frame));
  }

  controls(): string[] {
    return this.texts.map((t) => JSON.parse(t).type as string);
  }

  speechControls(): string[] {
    return this.controls().filter(type => type !== 'capture_window');
  }

  cuts(): string[] {
    return this.speechControls().filter((type) => type !== 'caller_started_speaking' && type !== 'cut_quiet');
  }
}

function harness(opts: { microphone?: string; note?: string; clock?: FakeCaptionClock } = {}): Harness {
  const states: CallState[] = [];
  const problems: string[] = [];
  const devices: FakeDevice[] = [];
  const sockets: FakeSocket[] = [];
  const askedFor: (string | null)[] = [];
  const deviceNote = opts.note ?? null;
  let onFrame: ((samples: Float32Array, speaker?: Float32Array) => void) | null = null;
  let pending: (() => void) | null = null;
  let slow = false;
  let failure: unknown = null;
  let socketFailure: unknown = null;
  let mintFailure: unknown = null;
  let slowMint = false;
  let pendingMint: (() => void) | null = null;
  const minted: string[] = [];
  let releases = 0;
  let deviceCloseError: unknown = null;
  let upgradeCarried = true;
  let probeFailure: unknown = null;

  const ports: CallPorts = {
    prime: () => undefined,
    release: () => {
      releases++;
    },
    openAudio: async (frameSink, deviceId) => {
      onFrame = frameSink;
      askedFor.push(deviceId);
      if (slow) await new Promise<void>((resolve) => (pending = resolve));
      if (failure !== null) throw failure;
      const device = new FakeDevice(opts.clock);
      device.closeError = deviceCloseError;
      device.note = deviceNote;
      devices.push(device);
      return device;
    },
    mintSocketTicket: async (threadId) => {
      if (slowMint) await new Promise<void>((resolve) => (pendingMint = resolve));
      if (mintFailure !== null) throw mintFailure;
      minted.push(threadId);
      return `ticket-for-${threadId}`;
    },
    openSocket: (threadId, ticket, handlers) => {
      if (socketFailure !== null) throw socketFailure;
      const socket = new FakeSocket(threadId, ticket, handlers);
      sockets.push(socket);
      return socket;
    },
    probeUpgrade: () =>
      probeFailure !== null ? Promise.reject(probeFailure) : Promise.resolve(upgradeCarried),
  };

  const runner = createCallRunner({
    ports,
    microphone: () => opts.microphone ?? null,
    onState: (state) => states.push(state),
    onProblem: (message) => problems.push(message),
  });

  return {
    runner,
    ports,
    states,
    problems,
    devices,
    sockets,
    last: () => states[states.length - 1],
    socket: () => sockets[sockets.length - 1],
    device: () => devices[devices.length - 1],
    askedFor,
    pair: (mic, speaker) => onFrame?.(mic, speaker),
    capture(rms, frames = 1) {
      const samples = new Float32Array(CAPTURE_FRAME_SAMPLES).fill(rms);
      for (let i = 0; i < frames; i++) onFrame?.(samples);
    },
    speak(frames = SPEECH_GATE_DEFAULTS.framesToOpen) {
      this.capture(SPEECH_GATE_DEFAULTS.threshold * 2, frames);
    },
    hush(frames = SPEECH_GATE_DEFAULTS.framesToClose) {
      this.capture(SPEECH_GATE_DEFAULTS.threshold / 2, frames);
    },
    releases: () => releases,
    armSlowAudio() {
      slow = true;
    },
    armAudioFailure(error) {
      failure = error;
    },
    armCloseFailure(error) {
      deviceCloseError = error;
    },
    armSocketFailure(error) {
      socketFailure = error;
    },
    armMintFailure(error) {
      mintFailure = error;
    },
    armSlowMint() {
      slowMint = true;
    },
    async releaseMint() {
      slowMint = false;
      pendingMint?.();
      pendingMint = null;
      await Promise.resolve();
      await Promise.resolve();
    },
    minted,
    armBlockedUpgrade() {
      upgradeCarried = false;
    },
    armProbeFailure(error) {
      probeFailure = error;
    },
    async settleProbe() {
      await Promise.resolve();
      await Promise.resolve();
    },
    async releaseAudio() {
      slow = false;
      pending?.();
      pending = null;
      await Promise.resolve();
      await Promise.resolve();
    },
  };
}

const STARTED = {
  type: 'session_started',
  audio: { sample_rate_hz: 24_000, channels: 1, encoding: 'pcm_s16le' },
};

async function liveCall(clock?: FakeCaptionClock): Promise<Harness> {
  const h = harness({ clock });
  h.runner.press(THREAD);
  await Promise.resolve();
  await Promise.resolve();
  h.socket().handlers.onOpen();
  h.socket().say(STARTED);
  return h;
}

describe('playback-synced live captions', () => {
  const leadMs = PLAYBACK_LEAD_SECONDS * 1_000;
  const originWaitMs = PLAYBACK_LEAD_MAX_SECONDS * 1_000;
  const chunk = floatToPcm16(new Float32Array([0.2]));

  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function say(h: Harness, text: string, at_ms?: number) {
    h.socket().say({ type: 'talker_transcript', text, at_ms });
  }

  it('takes the floor immediately, then waits for audio and preserves burst order', async () => {
    const h = await liveCall(new FakeCaptionClock());
    const reply_event_id = '00000000-0000-4000-8000-000000000001';
    h.socket().say({ type: 'talker_transcript', text: 'One ', at_ms: 0, reply_event_id });
    say(h, 'two ', 300);
    say(h, 'three ', 100);
    say(h, 'four.');
    expect(h.last().phase).toBe('speaking');
    vi.advanceTimersByTime(100);
    expect(h.last().said).toBe('');
    h.socket().handlers.onAudio(chunk);
    vi.advanceTimersByTime(leadMs - 1);
    expect(h.last().said).toBe('');
    vi.advanceTimersByTime(2);
    expect(h.last()).toMatchObject({ said: 'One ', replyEventId: reply_event_id });
    vi.advanceTimersByTime(298);
    expect(h.last().said).toBe('One ');
    vi.advanceTimersByTime(2);
    expect(h.last().said).toBe('One two three four.');
  });

  it('checks the audio clock when the caption timer wakes before the speaker', async () => {
    const clock = new FakeCaptionClock();
    const h = await liveCall(clock);
    h.socket().handlers.onAudio(chunk);
    say(h, 'One', 0);
    clock.frozenAt = 0;
    vi.advanceTimersByTime(leadMs * 2);
    expect(h.last().said).toBe('');
    clock.frozenAt = undefined;
    vi.advanceTimersByTime(leadMs);
    expect(h.last().said).toBe('One');
  });

  it('holds a legacy caption for audio already queued rather than showing it on arrival', async () => {
    const h = await liveCall(new FakeCaptionClock());
    h.socket().handlers.onAudio(chunk);
    say(h, 'One');
    expect(h.last().said).toBe('');
    vi.advanceTimersByTime(leadMs + 501);
    expect(h.last().said).toBe('One');
  });

  it.each([true, false])('keeps the real playback origin when speech straddles a Live turn boundary (new audio: %s)', async newAudio => {
    const clock = new FakeCaptionClock();
    const h = await liveCall(clock);
    h.socket().handlers.onAudio(chunk);
    say(h, 'Previous', 0);
    vi.advanceTimersByTime(leadMs + 501);
    clock.drain(1);
    vi.advanceTimersByTime(700);
    h.socket().handlers.onAudio(chunk);
    expect(h.device().lastReply).toBe(1);
    h.socket().say({ type: 'talker_turn_ended', split_after_ms: 700 });
    say(h, 'Next', 0);
    expect(h.last().said).not.toContain('Next');
    if (newAudio) h.socket().handlers.onAudio(chunk);
    vi.advanceTimersByTime(leadMs - 1);
    expect(h.last().said).not.toContain('Next');
    vi.advanceTimersByTime(2);
    expect(h.last().said).toBe('Next');
    expect(h.last().replyCount).toBe(2);
  });

  it('does not hand off queued ending audio at an authoritative reply boundary', async () => {
    const clock = new FakeCaptionClock();
    const h = await liveCall(clock);
    clock.queue(1, 0.25, PLAYBACK_LEAD_SECONDS);
    say(h, 'First', 0);
    vi.advanceTimersByTime(leadMs + 250);
    clock.drain(1);
    vi.advanceTimersByTime(800);
    clock.queue(1, 0.5, PLAYBACK_LEAD_SECONDS);
    h.socket().say({ type: 'talker_turn_ended' });
    expect(clock.origin(2)).toBeUndefined();
    expect(clock.endsAt(1)).toBeDefined();
    expect(clock.stop()).toEqual([{ reply: 1, played_ms: 250 }]);
  });

  it('holds a post-stall caption until its rescheduled audio chunk plays', async () => {
    const clock = new FakeCaptionClock();
    const h = await liveCall(clock);
    clock.queue(1, 0.25, PLAYBACK_LEAD_SECONDS);
    say(h, 'First ', 0);
    vi.advanceTimersByTime(leadMs + 250);
    expect(h.last().said).toBe('First ');
    clock.drain(1);
    vi.advanceTimersByTime(500);
    clock.queue(1, 0.25, PLAYBACK_LEAD_MAX_SECONDS);
    say(h, 'second', 250);
    vi.advanceTimersByTime(originWaitMs - 1);
    expect(h.last().said).toBe('First ');
    vi.advanceTimersByTime(2);
    expect(h.last().said).toBe('First second');
  });

  it('keeps the ended reply visible and reveals during its drain without taking the floor again', async () => {
    const clock = new FakeCaptionClock();
    const h = await liveCall(clock);
    h.socket().handlers.onAudio(chunk);
    say(h, 'One ', 0);
    say(h, 'two ', 250);
    say(h, 'three.', 900);
    vi.advanceTimersByTime(leadMs + 1);
    h.socket().say({ type: 'talker_turn_ended' });
    expect(h.last()).toMatchObject({ phase: 'listening', said: 'One ' });
    vi.advanceTimersByTime(250);
    expect(h.last()).toMatchObject({ phase: 'listening', said: 'One two ' });
    clock.drain(1);
    expect(h.states[h.states.length - 2]).toMatchObject({ phase: 'listening', said: 'One two three.' });
    expect(h.last().said).toBe('');
  });

  it.each(['barge-in', 'interrupted', 'socket close', 'hangup'])('cancels unrevealed captions on %s', async how => {
    const clock = new FakeCaptionClock();
    const h = await liveCall(clock);
    h.socket().handlers.onAudio(chunk);
    say(h, 'One ', 0);
    say(h, 'unplayed', 400);
    vi.advanceTimersByTime(leadMs + 1);
    h.socket().say({ type: 'talker_turn_ended' });
    if (how === 'barge-in') {
      h.device().playing = true;
      h.speak(CUT_LOUD_FRAMES);
    } else if (how === 'interrupted') {
      h.socket().say({ type: 'interrupted' });
    } else if (how === 'socket close') {
      h.socket().handlers.onClose();
    } else {
      h.runner.leave();
    }
    clock.drain(1);
    vi.advanceTimersByTime(1000);
    expect(h.states.map(state => state.said)).not.toContain('One unplayed');
    expect(h.last().said).toBe('');
  });
});

describe('placing a call', () => {
  afterEach(() => observeSourceGeneration(null));

  it('does not mint a current ticket for a press held across restore by microphone permission', async () => {
    const h = harness();
    h.armSlowAudio();
    h.runner.press(THREAD);
    observeSourceGeneration('11111111-1111-4111-8111-111111111111');
    await h.releaseAudio();
    expect(h.minted).toEqual([]);
    expect(h.sockets).toEqual([]);
    expect(h.device().closes).toBe(1);
    expect(h.last().note).toContain('Workspace restored');
  });

  it('does not dial a ticket whose mint finished after restore', async () => {
    const h = harness();
    h.armSlowMint();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    observeSourceGeneration('11111111-1111-4111-8111-111111111111');
    await h.releaseMint();
    expect(h.sockets).toEqual([]);
    expect(h.device().closes).toBe(1);
    expect(h.last().note).toContain('Workspace restored');
  });

  it('opens the microphone before the socket', async () => {
    const h = harness();
    h.runner.press(THREAD);
    expect(h.sockets).toHaveLength(0);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.devices).toHaveLength(1);
    expect(h.socket().threadId).toBe(THREAD);
  });

  it('dials with a ticket minted for this thread, after the microphone opens', async () => {
    const h = harness();
    h.armSlowAudio();
    h.runner.press(THREAD);
    await Promise.resolve();
    expect(h.minted).toHaveLength(0);
    await h.releaseAudio();
    await Promise.resolve();
    expect(h.minted).toEqual([THREAD]);
    expect(h.socket().ticket).toBe(`ticket-for-${THREAD}`);
  });

  it('is listening once the engine says the call is up', async () => {
    const h = await liveCall();
    expect(h.last().phase).toBe('listening');
  });
});

describe('which microphone a call opens', () => {
  it('names none until the reader picks one', async () => {
    const h = harness();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.askedFor).toEqual([null]);
  });

  it('carries the picked device down to the port', async () => {
    const h = harness({ microphone: 'headset' });
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.askedFor).toEqual(['headset']);
  });

  it('says out loud when the port had to settle for another device', async () => {
    const h = harness({ microphone: 'headset', note: 'the headset is gone' });
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.problems).toEqual(['the headset is gone']);
    expect(h.last().phase).not.toBe('idle');
  });

  it('says nothing when the picked device opened', async () => {
    const h = harness({ microphone: 'headset' });
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.problems).toEqual([]);
  });
});

describe('audio in both directions', () => {
  let h: Harness;
  beforeEach(async () => {
    h = await liveCall();
  });

  it('sends captured frames as the PCM the socket names', () => {
    h.capture(0.1);
    expect(h.socket().audio).toHaveLength(1);
    expect(h.socket().audio[0].byteLength).toBe(CAPTURE_FRAME_SAMPLES * 2);
  });

  it('holds speech from the first frame during microphone setup until the call is live', async () => {
    const cold = harness();
    cold.armSlowAudio();
    cold.runner.press(THREAD);
    cold.speak();
    expect(cold.last().utterance).toBe('live');
    expect(cold.sockets).toHaveLength(0);
    await cold.releaseAudio();
    cold.socket().handlers.onOpen();
    expect(cold.socket().audio).toHaveLength(0);
    cold.socket().say(STARTED);
    expect(cold.socket().audio).toHaveLength(SPEECH_GATE_DEFAULTS.framesToOpen);
  });

  it('plays what the talker says', () => {
    const pcm = floatToPcm16(new Float32Array(240));
    h.socket().handlers.onAudio(pcm);
    expect(h.device().played).toEqual([pcm]);
  });
});

describe('speaker envelope over the microphone', () => {
  const levels = [0.12, 0.3, 0.14, 0.24, 0.09, 0.2, 0.26, 0.1];
  const frame = (level: number) => new Float32Array(CAPTURE_FRAME_SAMPLES).fill(level);
  const pair = (h: Harness, mic: number, speaker: number) =>
    h.pair(frame(mic), frame(speaker).map((x, i) => i % 2 ? x : -x));
  const samples = (h: Harness) => h.socket().audio.map(pcm => new Int16Array(pcm)[0]);
  const speech = 0.18;
  const sent = new Int16Array(floatToPcm16(frame(speech)))[0];

  async function playing() {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'Checking now.' });
    h.device().playing = true;
    return h;
  }

  it.each([0, 0.05])('keeps speech mixed with echo when frame two has voice level %f', async second => {
    const h = await playing();
    const voice = [0, second, 0.05, 0.09, 0.06, 0.08, 0.04, 0];
    levels.forEach((level, i) => pair(h, Math.hypot(level / 2, voice[i]), level));
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h)).toHaveLength(voice.filter(Boolean).length);
  });

  it('keeps sustained speech across a whole echo window', async () => {
    const h = await playing();
    for (const level of levels) pair(h, Math.hypot(level / 2, 0.05), level);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h)).toHaveLength(levels.length);
  });

  it.each([0, 2])('keeps the first card snapshot across windows after %i playback cycles', async cycles => {
    const h = await playing();
    for (let i = 0; i < cycles; i++) for (const level of levels) pair(h, 0, level);
    levels.forEach((level, i) => pair(h, i < 6 ? 0.01 : speech, level));
    for (const level of levels) pair(h, speech, level);
    const events = h.socket().texts.map(s => JSON.parse(s));
    expect(events[0]).toEqual({ type: 'capture_window', active: true });
    expect(events[1].type).toBe('caller_started_speaking');
    expect(events.filter(e => e.type === 'capture_window').map(e => e.active)).toEqual([true, false]);
  });

  it('bounds the card snapshot before releasing a delayed onset', async () => {
    const h = await playing();
    for (const level of levels.slice(0, 3)) pair(h, speech, level);
    expect(h.socket().texts.map(s => JSON.parse(s))).toEqual([{ type: 'capture_window', active: true }]);
    for (const level of levels.slice(3)) pair(h, speech, level);
    const events = h.socket().texts.map(s => JSON.parse(s));
    expect(events[1].type).toBe('caller_started_speaking');
    expect(events[events.length - 1]).toEqual({ type: 'capture_window', active: false });
  });

  it.each([5, 7])('drains %i buffered speech frames before hang-up', async count => {
    const h = await playing();
    for (const level of levels.slice(0, count)) pair(h, speech, level);
    h.runner.leave();
    expect(samples(h)).toEqual(Array(count).fill(sent));
    expect(h.socket().wire.slice(-1)[0]).toBe('hang_up');
  });

  it('discards matched echo on hang-up even in a partial window', async () => {
    const h = await playing();
    for (const level of levels.slice(0, 6)) pair(h, -level / 2, level);
    h.runner.press(THREAD);
    expect(samples(h)).toEqual([]);
    expect(h.socket().cuts()).toEqual(['hang_up']);
  });

  it.each([0, 3, 9, 15])('rejects a distorted echo delayed %i frames even through a pause', async delay => {
    const h = await playing();
    for (let i = 0; i < levels.length + delay; i++) {
      pair(h, -(levels[i - delay] ?? 0) / 2, levels[i] ?? 0);
    }
    expect(h.socket().speechControls()).toEqual([]);
    expect(samples(h)).toEqual([]);
    for (const level of levels) pair(h, speech, level);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h)).toEqual(levels.map(() => sent));
  });

  it.each([0.79, 0.81])('uses the 0.8 correlation boundary at %f', async r => {
    const h = await playing();
    for (let i = 0; i < 8; i++) {
      const signal = i % 2 ? 1 : -1;
      const noise = i % 4 < 2 ? 1 : -1;
      pair(h, 0.2 + 0.05 * (signal * r + noise * Math.sqrt(1 - r * r)), 0.2 + 0.05 * signal);
    }
    expect(samples(h)).toHaveLength(r < 0.8 ? 8 : 0);
  });

  it('keeps an interruption that begins between echo windows', async () => {
    const h = await playing();
    for (const level of [...levels, ...levels.slice(0, 3)]) pair(h, -level / 2, level);
    for (const level of levels) pair(h, speech, level);
    expect(samples(h)).toEqual(levels.map(() => sent));
  });

  it('holds speech from the first playing frame until the eighth frame', async () => {
    const h = await playing();
    for (const level of levels.slice(0, -1)) pair(h, speech, level);
    expect(h.socket().speechControls()).toEqual([]);
    expect(samples(h)).toEqual([]);
    pair(h, speech, levels[7]);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h)).toEqual(levels.map(() => sent));
  });

  it.each([4, 10])('waits for the fall of a %i-frame syllable before discarding its echo', async length => {
    const h = await playing();
    for (let i = 0; i < length; i++) pair(h, -0.1, 0.2);
    expect(h.socket().speechControls()).toEqual([]);
    for (let i = 0; i < 8; i++) pair(h, 0, 0);
    expect(h.socket().speechControls()).toEqual([]);
    for (const level of levels) pair(h, speech, level);
    expect(samples(h).filter(x => x !== 0)).toEqual(levels.map(() => sent));
  });

  it('releases a headset voice when the reference falls and the voice continues', async () => {
    const h = await playing();
    for (let i = 0; i < 9; i++) pair(h, speech, 0.2);
    expect(h.socket().speechControls()).toEqual([]);
    pair(h, speech, 0);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h)).toEqual(Array(10).fill(sent));
  });

  it('favours a caller after 600 ms of indistinguishable sustained sound', async () => {
    const h = await playing();
    const limit = Math.ceil(600 / CAPTURE_FRAME_MS);
    for (let i = 1; i < limit; i++) pair(h, speech, 0.2);
    expect(h.socket().speechControls()).toEqual([]);
    pair(h, speech, 0.2);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h)).toHaveLength(limit);
  });

  it('counts echo as quiet after speech and keeps it out of a pending cut', async () => {
    const h = await playing();
    h.speak(CUT_LOUD_FRAMES - 1);
    for (let i = 0; i < 5; i++) {
      for (const level of levels) pair(h, -level / 2, level);
    }
    expect(h.socket().cuts()).toEqual([]);
    expect(samples(h)).toHaveLength(CUT_LOUD_FRAMES - 1);
    for (const level of levels) pair(h, speech, level);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(samples(h).every(x => x > 0)).toBe(true);
  });
});

describe('barge-in', () => {
  it('cuts audio before text, discards in-flight frames and admits the next reply', async () => {
    const h = await liveCall();
    const pcm = new Int16Array(CAPTURE_FRAME_SAMPLES).fill(4000).buffer;
    h.socket().handlers.onAudio(pcm);
    h.device().playing = true;
    h.speak(CUT_LOUD_FRAMES);
    expect(h.device().stops).toBe(1);
    expect(h.socket().texts.map(t => JSON.parse(t))).toContainEqual({ type: 'barge_in', reply: 1 });
    h.socket().handlers.onAudio(pcm);
    h.socket().say({ type: 'talker_transcript', text: 'tail' });
    expect(h.last().phase).toBe('listening');
    expect(h.device().played).toHaveLength(1);
    h.socket().say({ type: 'talker_turn_ended' });
    h.socket().handlers.onAudio(pcm);
    expect(h.device().played).toHaveLength(2);
  });

  it('cuts only the local queue after done', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'answer' });
    h.socket().say({ type: 'talker_turn_ended' });
    h.device().playing = true;
    h.speak(CUT_LOUD_FRAMES);
    expect(h.device().stops).toBe(1);
    expect(h.socket().cuts()).toEqual([]);
  });

  it('keeps delayed speaker leakage out of caller evidence and the held onset', async () => {
    const h = await liveCall();
    h.device().playing = true;
    const speaker = Float32Array.from({ length: CAPTURE_FRAME_SAMPLES }, (_, i) => Math.sin(i * 0.13) * 0.4);
    const silence = new Float32Array(speaker.length);
    h.pair(silence, speaker);
    for (let i = 0; i < 6; i++) h.pair(speaker.map(x => x / 2), speaker);
    expect(h.socket().controls()).toEqual([]);
    expect(h.socket().audio).toHaveLength(0);
    h.speak(CUT_LOUD_FRAMES);
    expect(h.socket().audio.every(pcm => new Int16Array(pcm).every(x => x >= 0))).toBe(true);
  });

  it('cuts the talker off after a run of loud frames', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'one moment' });
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(CUT_LOUD_FRAMES);
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(h.device().stops).toBeGreaterThan(0);
    expect(h.last().phase).toBe('listening');
  });

  it('stays quiet while the talker is not speaking', async () => {
    const h = await liveCall();
    h.speak(SPEECH_GATE_DEFAULTS.framesToOpen * 3);
    expect(h.socket().cuts()).toEqual([]);
  });

  it('stays quiet when the caller is quiet', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'one moment' });
    h.hush(SPEECH_GATE_DEFAULTS.framesToOpen * 3);
    expect(h.socket().cuts()).toEqual([]);
  });

  it('leaves the gate open across the cut it makes', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'one moment' });
    h.speak(CUT_LOUD_FRAMES);
    h.speak(SPEECH_GATE_DEFAULTS.framesToOpen);
    expect(h.last().utteranceCount).toBe(1);
  });

  it('stays quiet for a caller who never stopped talking', async () => {
    const h = await liveCall();
    h.speak();
    expect(h.last().utterance).toBe('live');
    h.socket().say({ type: 'talker_transcript', text: 'here is the answer' });
    h.speak(CUT_LOUD_FRAMES);
    expect(h.socket().cuts()).toEqual([]);
    expect(h.device().stops).toBe(0);
    expect(h.last().phase).toBe('speaking');
  });

  it('stays quiet for a caller drawing breath mid-sentence', async () => {
    const h = await liveCall();
    h.speak();
    h.hush();
    h.socket().say({ type: 'talker_transcript', text: 'Still ' });
    h.speak(CUT_LOUD_FRAMES);
    expect(h.socket().cuts()).toEqual([]);
    expect(h.device().stops).toBe(0);
  });

  it('measures afresh only on the first delta of a reply', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'here ' });
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(SPEECH_GATE_DEFAULTS.framesToOpen - 1);
    h.socket().say({ type: 'talker_transcript', text: 'is the answer' });
    h.speak(1 + CUT_LOUD_FRAMES - SPEECH_GATE_DEFAULTS.framesToOpen);
    expect(h.socket().cuts()).toEqual(['barge_in']);
  });

  it('measures quiet with captured frames even if the page stalls', async () => {
    const h = await liveCall();
    vi.useFakeTimers();
    try {
      h.speak();
      h.socket().say({ type: 'talker_transcript', text: 'one moment' });
      vi.advanceTimersByTime(2_000);
      h.hush();
      h.speak(CUT_LOUD_FRAMES);
      expect(h.socket().cuts()).toEqual([]);

      h.hush(GAVE_UP_THE_FLOOR + SPEECH_GATE_DEFAULTS.framesToClose);
      h.speak(CUT_LOUD_FRAMES);
      expect(h.socket().cuts()).toEqual(['barge_in']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('cuts once however many breaths the caller takes over it', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'one moment' });
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(CUT_LOUD_FRAMES);
    h.hush();
    h.speak();
    expect(h.socket().cuts()).toEqual(['barge_in']);
    expect(h.device().stops).toBe(1);
  });
});

describe('a brief sound over the talker', () => {
  const { framesToOpen } = SPEECH_GATE_DEFAULTS;
  const pcm = new Int16Array(CAPTURE_FRAME_SAMPLES).fill(4000).buffer;
  const bargeIns = (h: Harness) =>
    h.socket().texts.map((t) => JSON.parse(t)).filter((control) => control.type === 'barge_in');

  async function replyPlaying(): Promise<Harness> {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'here is the answer' });
    h.socket().handlers.onAudio(pcm);
    h.device().playing = true;
    return h;
  }

  async function oldReplyPlaying(): Promise<Harness> {
    const h = await replyPlaying();
    h.socket().say({ type: 'talker_turn_ended' });
    expect(h.last().phase).toBe('listening');
    return h;
  }

  const onsets = (h: Harness) =>
    h.socket().texts.map((t) => JSON.parse(t)).filter((control) => control.type === 'caller_started_speaking');

  it('names the reply an onset spoke over', async () => {
    const h = await replyPlaying();
    h.speak(framesToOpen);
    expect(onsets(h)).toEqual([{ type: 'caller_started_speaking', over_reply: 1 }]);
  });

  it('names no reply for an onset in silence', async () => {
    const h = await liveCall();
    h.speak(framesToOpen);
    expect(onsets(h)).toEqual([{ type: 'caller_started_speaking' }]);
  });

  it('cuts nothing for a burst of four loud frames, and the talker keeps playing', async () => {
    const h = await replyPlaying();
    h.speak(CUT_LOUD_FRAMES - 1);
    h.hush();
    expect(h.socket().cuts()).toEqual([]);
    expect(h.device().stops).toBe(0);
    expect(h.last().phase).toBe('speaking');
    h.socket().handlers.onAudio(pcm);
    expect(h.device().played).toHaveLength(2);
  });

  it('cuts on the fifth loud frame, not before it', async () => {
    const h = await replyPlaying();
    h.speak(CUT_LOUD_FRAMES - 1);
    expect(h.socket().cuts()).toEqual([]);
    expect(h.device().stops).toBe(0);
    h.speak(1);
    expect(bargeIns(h)).toEqual([{ type: 'barge_in', reply: 1 }]);
    expect(h.device().stops).toBe(1);
  });

  it('gives up a pending cut whose loud frames are too sparse', async () => {
    const h = await replyPlaying();
    h.speak(framesToOpen);
    h.hush(PENDING_CUT_FRAMES_MAX - framesToOpen - 2);
    h.speak(1);
    h.hush(1);
    h.speak(CUT_LOUD_FRAMES);
    expect(h.socket().cuts()).toEqual([]);
    expect(h.device().stops).toBe(0);
  });

  it('names the next reply when the talker ends its turn inside the window', async () => {
    const h = await replyPlaying();
    h.speak(framesToOpen);
    h.socket().say({ type: 'talker_turn_ended' });
    h.socket().handlers.onAudio(pcm);
    h.speak(CUT_LOUD_FRAMES - framesToOpen);
    expect(bargeIns(h)).toEqual([{ type: 'barge_in', reply: 2 }]);
    expect(h.device().stops).toBe(1);
  });

  it('cuts an audio-first reply still in its lead', async () => {
    const h = await oldReplyPlaying();
    h.speak(framesToOpen);
    h.socket().handlers.onAudio(pcm);
    h.speak(CUT_LOUD_FRAMES - framesToOpen);
    expect(bargeIns(h)).toEqual([{ type: 'barge_in', reply: 2 }]);
    expect(h.device().stops).toBe(1);
  });

  it('cuts the next reply whose words arrive before its audio', async () => {
    const h = await oldReplyPlaying();
    h.speak(framesToOpen);
    h.socket().say({ type: 'talker_transcript', text: 'and another thing' });
    expect(h.last().phase).toBe('speaking');
    h.speak(CUT_LOUD_FRAMES - framesToOpen);
    expect(bargeIns(h)).toEqual([{ type: 'barge_in', reply: 2 }]);
    expect(h.device().stops).toBe(1);
  });

  it('stops only the local queue when nothing but earlier replies plays', async () => {
    const h = await oldReplyPlaying();
    h.speak(CUT_LOUD_FRAMES);
    expect(bargeIns(h)).toEqual([]);
    expect(h.device().stops).toBe(1);
  });

  it('cuts nothing when the playback ended inside the window', async () => {
    const h = await oldReplyPlaying();
    h.speak(framesToOpen);
    h.device().playing = false;
    h.speak(CUT_LOUD_FRAMES - framesToOpen);
    expect(h.socket().cuts()).toEqual([]);
    expect(h.device().stops).toBe(0);
  });
});

describe('a live utterance', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('opens after the run, and not before it', async () => {
    const h = await liveCall();
    h.speak(SPEECH_GATE_DEFAULTS.framesToOpen - 1);
    expect(h.last().utterance).toBe('none');
    h.speak(1);
    expect(h.last().utterance).toBe('live');
  });

  it('waits on the provider once the caller stops', async () => {
    const h = await liveCall();
    h.speak();
    h.hush();
    expect(h.last().utterance).toBe('landing');
  });

  it('is withdrawn when the words never come', async () => {
    const h = await liveCall();
    h.speak();
    h.hush();
    vi.advanceTimersByTime(LANDING_BOUND_MS);
    expect(h.last().utterance).toBe('none');
  });

  it('is withdrawn on time however much else the call is doing', async () => {
    const h = await liveCall();
    h.speak();
    h.hush();
    vi.advanceTimersByTime(LANDING_BOUND_MS / 2);
    h.socket().say({ type: 'talker_transcript', text: 'one ' });
    h.socket().say({ type: 'talker_transcript', text: 'moment' });
    vi.advanceTimersByTime(LANDING_BOUND_MS / 2);
    expect(h.last().utterance).toBe('none');
  });

  it('gets the longer bound once the engine has the words', async () => {
    const h = await liveCall();
    h.speak();
    h.hush();
    h.socket().say({ type: 'user_turn_ended', transcript: 'what is on today' });
    vi.advanceTimersByTime(LANDING_BOUND_MS);
    expect(h.last().utterance).toBe('transcribed');
    vi.advanceTimersByTime(WORDS_BOUND_MS);
    expect(h.last().utterance).toBe('none');
  });

  it('runs no clock while the caller is still talking', async () => {
    const h = await liveCall();
    h.speak();
    vi.advanceTimersByTime(LANDING_BOUND_MS + WORDS_BOUND_MS);
    expect(h.last().utterance).toBe('live');
  });

  it('leaves nothing running once the call is gone', async () => {
    const h = await liveCall();
    h.speak();
    h.hush();
    h.socket().handlers.onClose();
    expect(h.last().utterance).toBe('none');
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe('audio still leaving the speaker as the floor flips', () => {
  it('draws no utterance from echo the gate never hears', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'here is the answer' });
    h.hush(20);
    h.socket().say({ type: 'talker_turn_ended' });
    h.hush(20);
    expect(h.last().utterance).toBe('none');
    expect(h.socket().controls()).toEqual([]);
  });

  it('keeps independent speech that starts just before the flip', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'here is the answer' });
    h.speak(SPEECH_GATE_DEFAULTS.framesToOpen - 1);
    h.socket().say({ type: 'talker_turn_ended' });
    h.speak(1);
    expect(h.last().utterance).toBe('live');
  });

  it('keeps an open gate open, so a barge-in stays one utterance', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'here is the answer' });
    h.speak();
    h.socket().say({ type: 'talker_turn_ended' });
    h.speak(SPEECH_GATE_DEFAULTS.framesToOpen);
    expect(h.last().utteranceCount).toBe(1);
    expect(h.last().utterance).toBe('live');
  });
});

describe('audio sent over the talker', () => {
  const { threshold, framesToOpen } = SPEECH_GATE_DEFAULTS;
  const loud = threshold * 2;
  const quiet = (step: number) => threshold * step * 0.01;
  const firstSample = (pcm: ArrayBuffer) => new DataView(pcm).getInt16(0, true);
  const asSent = (rms: number) => firstSample(floatToPcm16(new Float32Array(1).fill(rms)));
  const onsetFramesMax = framesToOpen * ONSET_RUNS_HELD;

  async function talkerSpeaking(): Promise<Harness> {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'here is the answer' });
    expect(h.last().phase).toBe('speaking');
    return h;
  }

  it('sends no echo the gate calls quiet', async () => {
    const h = await talkerSpeaking();
    h.hush(GAVE_UP_THE_FLOOR);
    expect(h.socket().audio).toHaveLength(0);
  });

  it('sends the held onset first, oldest first, when the caller cuts in', async () => {
    const h = await talkerSpeaking();
    h.hush(GAVE_UP_THE_FLOOR);
    const steps = Array.from({ length: onsetFramesMax + 5 }, (_, i) => i + 1);
    for (const step of steps) h.capture(quiet(step));
    h.speak(CUT_LOUD_FRAMES);
    expect(h.socket().cuts()).toEqual(['barge_in']);

    const quietKept = steps.slice(-(onsetFramesMax - (framesToOpen - 1)));
    expect(h.socket().audio.map(firstSample)).toEqual([
      ...quietKept.map((step) => asSent(quiet(step))),
      ...Array<number>(CUT_LOUD_FRAMES).fill(asSent(loud)),
    ]);
  });

  it('cuts playback before sending any buffered onset', async () => {
    const h = await talkerSpeaking();
    h.hush(GAVE_UP_THE_FLOOR);
    const send = vi.spyOn(h.socket(), 'sendAudio');
    const cut = vi.spyOn(h.device(), 'stopPlayback');
    h.speak(CUT_LOUD_FRAMES);

    expect(send.mock.calls.length).toBeGreaterThan(0);
    expect(cut).toHaveBeenCalledOnce();
    const sends = send.mock.invocationCallOrder;
    expect(sends[0]).toBeGreaterThan(cut.mock.invocationCallOrder[0]);
  });

  it('sends nothing between the onset and the cut, then every held frame', async () => {
    const h = await talkerSpeaking();
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(CUT_LOUD_FRAMES);
    const held = onsetFramesMax - (framesToOpen - 1) + CUT_LOUD_FRAMES;
    expect(h.socket().wire).toEqual([
      'caller_started_speaking',
      'barge_in',
      ...Array<string>(held).fill('audio'),
    ]);
  });

  it('sends every held frame after the onset when a burst cuts nothing', async () => {
    const h = await talkerSpeaking();
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(CUT_LOUD_FRAMES - 1);
    h.hush();
    const held = onsetFramesMax - (framesToOpen - 1) + (CUT_LOUD_FRAMES - 1) + (SPEECH_GATE_DEFAULTS.framesToClose - 1);
    expect(h.socket().wire).toEqual(['caller_started_speaking', ...Array<string>(held).fill('audio')]);
    expect(h.device().stops).toBe(0);
  });

  it('sends every held frame before the hang-up when the caller ends a pending cut', async () => {
    const h = await talkerSpeaking();
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(CUT_LOUD_FRAMES - 1);
    h.runner.press(THREAD);
    const held = onsetFramesMax - (framesToOpen - 1) + (CUT_LOUD_FRAMES - 1);
    expect(h.socket().wire).toEqual([
      'caller_started_speaking',
      ...Array<string>(held).fill('audio'),
      'hang_up',
    ]);
  });

  it('drops the held echo when the talker finishes uncut', async () => {
    const h = await talkerSpeaking();
    h.hush(5);
    h.socket().say({ type: 'talker_turn_ended' });
    h.hush(1);
    expect(h.socket().audio).toHaveLength(1);
  });

  it('holds echo until the reply has finished playing', async () => {
    const h = await talkerSpeaking();
    h.device().playing = true;
    h.socket().say({ type: 'talker_turn_ended' });
    expect(h.last().phase).toBe('listening');
    h.hush(GAVE_UP_THE_FLOOR);
    expect(h.socket().audio).toHaveLength(0);

    h.device().playing = false;
    h.hush(1);
    expect(h.socket().audio).toHaveLength(1);
  });
});

describe('every way a call ends releases the microphone', () => {
  it('a second press, then the engine confirming', async () => {
    const h = await liveCall();
    h.runner.press(THREAD);
    expect(h.socket().controls()).toEqual(['hang_up']);
    h.socket().say({ type: 'session_ended', reason: 'hangup' });
    expect(h.last().phase).toBe('idle');
    expect(h.device().closes).toBe(1);
    expect(h.socket().closes).toBe(1);
  });

  it('leaving the thread', async () => {
    const h = await liveCall();
    h.runner.leave();
    expect(h.socket().controls()).toEqual(['hang_up']);
    h.socket().handlers.onClose();
    expect(h.device().closes).toBe(1);
  });

  it('the socket dying with no goodbye', async () => {
    const h = await liveCall();
    h.socket().handlers.onClose();
    expect(h.last().phase).toBe('idle');
    expect(h.device().closes).toBe(1);
  });

  it('the engine ending the session on its own', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'session_ended', reason: 'provider_failed' });
    expect(h.device().closes).toBe(1);
  });

  it('a refused microphone, with no socket ever opened', async () => {
    const h = harness();
    h.armAudioFailure(new CallSetupError('No microphone was found on this device.'));
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.sockets).toHaveLength(0);
    expect(h.last().phase).toBe('idle');
    expect(h.last().note).toBe('No microphone was found on this device.');
    expect(h.releases()).toBe(1);
  });

  it('a refused handshake, which the browser will not explain', async () => {
    const h = harness();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.socket().handlers.onClose();
    expect(h.device().closes).toBe(1);
    expect(h.last().phase).toBe('idle');
  });

  it('a socket the browser refuses to build at all', async () => {
    const h = harness();
    h.armSocketFailure(new SyntaxError('unsupported URL'));
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.device().closes).toBe(1);
    expect(h.last().phase).toBe('idle');
    expect(h.last().note).toBe(UNEXPECTED_SETUP_FAILURE);
  });

  it('a refused mint shows the engine\'s reason and releases the microphone', async () => {
    const h = harness();
    const reason = 'Only one of your own devices can place a call.';
    h.armMintFailure(new CallSetupError(reason));
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(h.last().phase).toBe('idle');
    expect(h.last().note).toBe(reason);
    expect(h.last().note).not.toBe(CALL_REFUSED);
    expect(h.device().closes).toBe(1);
    expect(h.sockets).toHaveLength(0);
  });

  it('a call hung up while its ticket mints never dials', async () => {
    const h = harness();
    h.armSlowMint();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.runner.press(THREAD);
    expect(h.device().closes).toBe(1);
    await h.releaseMint();
    expect(h.sockets).toHaveLength(0);
    expect(h.device().closes).toBe(1);
  });

  it('closes only once, however many endings arrive', async () => {
    const h = await liveCall();
    h.runner.press(THREAD);
    h.socket().say({ type: 'session_ended', reason: 'hangup' });
    h.socket().handlers.onClose();
    expect(h.device().closes).toBe(1);
  });
});

describe('why a handshake was refused', () => {
  async function refused(block: boolean): Promise<Harness> {
    const h = harness();
    if (block) h.armBlockedUpgrade();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.socket().handlers.onClose();
    await h.settleProbe();
    return h;
  }

  it('blames the engine when an upgrade does reach it', async () => {
    const h = await refused(false);
    expect(h.problems).toEqual([CALL_REFUSED]);
  });

  it('blames the route when the echo cannot upgrade either', async () => {
    const h = await refused(true);
    expect(h.problems).toEqual([NO_ROUTE_FOR_A_CALL]);
  });

  it('says nothing at all until the probe has answered', async () => {
    const h = harness();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.socket().handlers.onClose();
    expect(h.problems).toEqual([]);
  });

  it('keeps the engine-side reason when the probe itself cannot run', async () => {
    const h = harness();
    h.armProbeFailure(new Error('no socket here'));
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.socket().handlers.onClose();
    await h.settleProbe();
    expect(h.problems).toEqual([CALL_REFUSED]);
  });

  it('drops an answer that a newer call has overtaken', async () => {
    const h = harness();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.socket().handlers.onClose();
    h.runner.press(THREAD);
    await h.settleProbe();
    expect(h.problems).toEqual([]);
  });
});

describe('a refusal that is not plain English', () => {
  it('is replaced rather than shown as jargon', async () => {
    const h = harness();
    h.armAudioFailure(new TypeError('undefined is not an object'));
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.last().note).toBe(UNEXPECTED_SETUP_FAILURE);
  });
});

describe('a microphone that arrives after its call ended', () => {
  it('is closed rather than left listening', async () => {
    const h = harness();
    h.armSlowAudio();
    h.runner.press(THREAD);
    h.runner.press(THREAD);
    expect(h.last().phase).toBe('idle');
    await h.releaseAudio();
    expect(h.devices).toHaveLength(1);
    expect(h.device().closes).toBe(1);
    expect(h.sockets).toHaveLength(0);
    expect(h.releases()).toBe(0);
  });
});

describe('a microphone that will not close', () => {
  it('says so, because the recording indicator stays lit', async () => {
    const h = await liveCall();
    h.device().closeError = new Error('device busy');
    h.socket().handlers.onClose();
    await Promise.resolve();
    await Promise.resolve();
    expect(h.problems.join(' ')).toContain('microphone could not be released');
  });

  it('says so for a microphone that arrived after its call ended', async () => {
    const h = harness();
    h.armSlowAudio();
    h.armCloseFailure(new Error('device busy'));
    h.runner.press(THREAD);
    h.runner.press(THREAD);
    await h.releaseAudio();
    await Promise.resolve();
    await Promise.resolve();
    expect(h.device().closes).toBe(1);
    expect(h.problems.join(' ')).toContain('microphone could not be released');
  });
});

describe('the frames a call sends', () => {
  it('report quiet for the cut reply even after its end', async () => {
    const h = await liveCall();
    h.socket().say({ type: 'talker_transcript', text: 'hm' });
    h.hush(GAVE_UP_THE_FLOOR);
    h.speak(CUT_LOUD_FRAMES);
    h.socket().say({ type: 'talker_turn_ended' });
    h.hush();
    const texts = h.socket().texts;
    expect(JSON.parse(texts[texts.length - 1])).toEqual({ type: 'cut_quiet', reply: 1 });
    h.runner.press(THREAD);
    expect(new Set(h.socket().controls())).toEqual(
      new Set(['barge_in', 'caller_started_speaking', 'cut_quiet', 'hang_up']),
    );
  });

  it('tell the engine the caller opened their mouth, cut or no cut', async () => {
    const h = await liveCall();
    h.speak();
    expect(h.socket().controls()).toEqual(['caller_started_speaking']);
    expect(h.device().stops).toBe(0);
  });

  it('tell it about a caller who started before the session was up', async () => {
    const h = harness();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    h.speak();
    expect(h.socket().controls()).toEqual([]);
    h.socket().say(STARTED);
    expect(h.socket().controls()).toEqual(['caller_started_speaking']);
  });
});

describe('audio captured before the handshake', () => {
  async function connecting(): Promise<Harness> {
    const h = harness();
    h.runner.press(THREAD);
    await Promise.resolve();
    await Promise.resolve();
    return h;
  }

  it('raises the bubble without waiting for the session', async () => {
    const h = await connecting();
    h.speak();
    expect(h.last().phase).toBe('connecting');
    expect(h.last().utterance).toBe('live');
  });

  it('is held rather than sent, then flushed when the session opens', async () => {
    const h = await connecting();
    h.speak();
    expect(h.socket().audio).toHaveLength(0);

    h.socket().handlers.onOpen();
    h.socket().say(STARTED);
    expect(h.socket().audio).toHaveLength(SPEECH_GATE_DEFAULTS.framesToOpen);
  });

  it('goes up in the order it was spoken, ahead of what follows', async () => {
    const h = await connecting();
    const loud = SPEECH_GATE_DEFAULTS.threshold * 2;
    h.capture(loud, 1);
    h.capture(loud / 2, 1);
    h.socket().handlers.onOpen();
    h.socket().say(STARTED);
    h.capture(loud / 4, 1);

    const sent = h.socket().audio.map(pcm => new DataView(pcm).getInt16(0, true));
    expect(sent).toEqual([...sent].sort((a, b) => b - a));
    expect(sent).toHaveLength(3);
  });

  it('drops the oldest frames past its bound', async () => {
    const h = await connecting();
    h.capture(SPEECH_GATE_DEFAULTS.threshold / 2, PREROLL_FRAMES_MAX + 40);
    h.socket().handlers.onOpen();
    h.socket().say(STARTED);
    expect(h.socket().audio.length).toBe(PREROLL_FRAMES_MAX);
    expect(h.socket().audio.length).toBeGreaterThan(0);
  });

  it('runs no withdrawal clock while the call is still connecting', async () => {
    vi.useFakeTimers();
    try {
      const h = await connecting();
      h.speak();
      h.hush();
      expect(h.last().utterance).toBe('landing');

      vi.advanceTimersByTime(LANDING_BOUND_MS * 3);
      expect(h.last().utterance).toBe('landing');

      h.socket().handlers.onOpen();
      h.socket().say(STARTED);
      vi.advanceTimersByTime(LANDING_BOUND_MS);
      expect(h.last().utterance).toBe('none');
    } finally {
      vi.useRealTimers();
    }
  });

  it('is dropped outright when the call is torn down', async () => {
    const h = await connecting();
    h.capture(SPEECH_GATE_DEFAULTS.threshold / 2, 5);
    h.socket().handlers.onClose();
    await h.settleProbe();

    const second = await (async () => {
      h.runner.press(THREAD);
      await Promise.resolve();
      await Promise.resolve();
      return h.socket();
    })();
    second.handlers.onOpen();
    second.say(STARTED);
    expect(second.audio).toHaveLength(0);
  });
});

describe('the setup deadline', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it.each(['microphone', 'ticket', 'socket', 'voice service'])('releases a stalled %s and permits retry', async stage => {
    const h = harness();
    if (stage === 'microphone') h.armSlowAudio();
    if (stage === 'ticket') h.armSlowMint();
    h.runner.press(THREAD);
    await vi.advanceTimersByTimeAsync(4000);
    if (stage === 'voice service') h.socket().handlers.onOpen();
    await vi.advanceTimersByTimeAsync(60000);
    expect(h.last().phase).toBe('idle');
    expect(h.last().note).toContain(stage);
    await h.releaseAudio();
    await h.releaseMint();
    expect(h.devices.every(d => d.closes === 1)).toBe(true);
    expect(h.sockets.every(s => s.closes === 1)).toBe(true);
    h.runner.press(THREAD);
    await vi.advanceTimersByTimeAsync(4000);
    h.socket().handlers.onOpen();
    h.socket().say(STARTED);
    await vi.advanceTimersByTimeAsync(60000);
    expect(h.last().phase).toBe('listening');
    h.runner.leave();
  });

  it('releases the device even if the peer never confirms hangup', async () => {
    const h = await liveCall();
    h.runner.press(THREAD);
    await vi.advanceTimersByTimeAsync(10000);
    expect(h.last().phase).toBe('idle');
    expect(h.device().closes).toBe(1);
  });
});
