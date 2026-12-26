import { SPEECH_GATE_DEFAULTS } from './speechGate';
import { type CallRunner, createCallRunner } from './call';
import type { CallState } from './callState';
import { CAPTURE_FRAME_SAMPLES, SAMPLE_RATE_HZ, CHANNELS } from './pcm';
import { ReplyPlayback, type AudioDevice, type CallPorts, type CaptionClock, type PlaybackGaps, type SocketHandlers } from './ports';
import { PLAYBACK_LEAD_SECONDS } from './schedule';

export const THREAD = 'thread-1';

export interface Harness {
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
  pair(mic: Float32Array, speaker?: Float32Array): void;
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

export class FakeCaptionClock implements CaptionClock {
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
  notes: string[] = [];
  notice?: (message: string) => void;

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

export function harness(opts: { microphone?: string; notes?: string[]; clock?: FakeCaptionClock } = {}): Harness {
  const states: CallState[] = [];
  const problems: string[] = [];
  const devices: FakeDevice[] = [];
  const sockets: FakeSocket[] = [];
  const askedFor: (string | null)[] = [];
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
    openAudio: async (frameSink, deviceId, _failure, _signal, _stage, notice) => {
      onFrame = frameSink;
      askedFor.push(deviceId);
      if (slow) await new Promise<void>((resolve) => (pending = resolve));
      if (failure !== null) throw failure;
      const device = new FakeDevice(opts.clock);
      device.closeError = deviceCloseError;
      device.notes = opts.notes ?? [];
      device.notice = notice;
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

export const STARTED = {
  type: 'session_started',
  audio: { sample_rate_hz: SAMPLE_RATE_HZ, channels: CHANNELS, encoding: 'pcm_s16le' },
};

export async function liveCall(clock?: FakeCaptionClock): Promise<Harness> {
  const h = harness({ clock });
  h.runner.press(THREAD);
  await Promise.resolve();
  await Promise.resolve();
  h.socket().handlers.onOpen();
  h.socket().say(STARTED);
  return h;
}
