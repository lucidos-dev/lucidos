import { ApiError, isTransportError, mintSocketTicket as postSocketTicket } from '../api/client';
import { CAPTURE_WORKLET_NAME, captureWorkletUrl } from './captureWorklet';
import { microphoneConstraints, openWithFallback } from './microphone';
import { frameEnergy } from './speechGate';
import { CHANNELS, SAMPLE_RATE_HZ, pcm16DurationSeconds, pcm16ToFloat } from './pcm';
import {
  CallSetupError,
  NO_MICROPHONE_API,
  NO_ROUTE_FOR_A_CALL,
  NO_WEB_AUDIO,
  microphoneRefusal,
  wrongAudioRate,
} from './refusals';
import { PLAYBACK_START, type Playback, placeChunk, restartPlayback } from './schedule';
import { voiceSocketUrl } from '../utils/socketUrl';
import { probeUpgrade } from '../utils/socketProbe';

export interface CallSocket {
  sendText(text: string): void;
  sendAudio(pcm: ArrayBuffer): void;
  close(): void;
}

export interface SocketHandlers {
  onOpen(): void;
  onText(text: string): void;
  onAudio(pcm: ArrayBuffer): void;
  onClose(): void;
}

export interface PlaybackGaps {
  count: number;
  seconds: number;
}

export class ReplyPlayback {
  private scheduled = new Map<number, { total: number; chunks: Set<{ start: number; seconds: number }> }>();

  schedule(reply: number, start: number, seconds: number): () => void {
    const row = this.scheduled.get(reply) ?? { total: 0, chunks: new Set<{ start: number; seconds: number }>() };
    this.scheduled.set(reply, row);
    const chunk = { start, seconds };
    row.total += seconds;
    row.chunks.add(chunk);
    for (const [id, prior] of this.scheduled) {
      if (id < reply && !prior.chunks.size) this.scheduled.delete(id);
    }
    return () => { row.chunks.delete(chunk); };
  }

  stop(at: number): { reply: number; played_ms: number }[] {
    const cuts = [];
    for (const [reply, row] of this.scheduled) {
      let left = 0;
      for (const { start, seconds } of row.chunks) left += Math.min(seconds, Math.max(0, start + seconds - at));
      if (left > 0) cuts.push({ reply, played_ms: Math.max(0, Math.floor((row.total - left) * 1000)) });
    }
    this.scheduled.clear();
    return cuts;
  }
}

export interface AudioDevice {
  note: string | null;
  play(pcm: ArrayBuffer, reply?: number): void;
  stopPlayback(): void | { reply: number; played_ms: number }[];
  isPlaying(reply?: number): boolean;
  playbackGaps(): PlaybackGaps;
  close(): Promise<void>;
}

export interface CallPorts {
  prime(): void;
  release(): void;
  openAudio(
    onFrame: (samples: Float32Array, speaker?: Float32Array) => void,
    deviceId: string | null,
    onFailure?: (message: string) => void,
    signal?: AbortSignal,
    stage?: (step: string) => void,
  ): Promise<AudioDevice>;
  mintSocketTicket(threadId: string, signal?: AbortSignal): Promise<string>;
  openSocket(threadId: string, ticket: string, handlers: SocketHandlers): CallSocket;
  probeUpgrade(): Promise<boolean>;
}

const CUT_FADE_SECONDS = 0.015;

type AudioContextCtor = new (options?: AudioContextOptions) => AudioContext;

function audioContextCtor(): AudioContextCtor | null {
  if (typeof window === 'undefined') return null;
  const legacy = (window as { webkitAudioContext?: AudioContextCtor }).webkitAudioContext;
  return (window.AudioContext as AudioContextCtor | undefined) ?? legacy ?? null;
}

let primed: AudioContext | null = null;

let primedTaken = false;

function primeContext(): void {
  const Ctor = audioContextCtor();
  if (!Ctor) return;
  if (!primed || primedTaken || primed.state === 'closed') {
    primed = new Ctor({ sampleRate: SAMPLE_RATE_HZ });
    primedTaken = false;
  }
  void primed.resume().catch(() => undefined);
}

function releaseContext(): void {
  if (primedTaken || !primed) return;
  const context = primed;
  primed = null;
  void context.close().catch(() => undefined);
}

export function playbackWatch(
  context: { currentTime: number; resume(): Promise<void> },
  failed: () => void,
) {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let previous = 0;
  let attempted = false;
  function check() {
    if (context.currentTime > previous) {
      previous = context.currentTime;
      attempted = false;
    } else if (attempted) {
      failed();
      return;
    } else {
      attempted = true;
      void context.resume().catch(() => undefined);
    }
    timer = setTimeout(check, 750);
  }
  return {
    start() {
      if (timer !== null) return;
      previous = context.currentTime;
      attempted = false;
      timer = setTimeout(check, 750);
    },
    stop() {
      if (timer !== null) clearTimeout(timer);
      timer = null;
    },
  };
}

async function openAudio(
  onFrame: (samples: Float32Array, speaker?: Float32Array) => void,
  deviceId: string | null,
  onFailure?: (message: string) => void,
  signal?: AbortSignal,
  stage?: (step: string) => void,
): Promise<AudioDevice> {
  const Ctor = audioContextCtor();
  if (!Ctor) throw new CallSetupError(NO_WEB_AUDIO);
  if (!navigator.mediaDevices?.getUserMedia) throw new CallSetupError(NO_MICROPHONE_API);

  let context: AudioContext;
  if (primedTaken) {
    context = new Ctor({ sampleRate: SAMPLE_RATE_HZ });
  } else {
    if (!primed || primed.state === 'closed') primed = new Ctor({ sampleRate: SAMPLE_RATE_HZ });
    context = primed;
    primedTaken = true;
  }

  let acquired: MediaStream | undefined;
  let closed = false;
  function abandonContext(): void {
    if (closed) return;
    closed = true;
    signal?.removeEventListener('abort', abandonContext);
    acquired?.getTracks().forEach(track => track.stop());
    if (primed === context) {
      primed = null;
      primedTaken = false;
    }
    void context.close().catch(() => undefined);
  }
  signal?.addEventListener('abort', abandonContext, { once: true });

  if (context.sampleRate !== SAMPLE_RATE_HZ) {
    abandonContext();
    throw new CallSetupError(wrongAudioRate(context.sampleRate, SAMPLE_RATE_HZ));
  }

  let stream: MediaStream;
  let note: string | null;
  try {
    ({ stream, note } = await openWithFallback(deviceId, async (id) => {
      signal?.throwIfAborted();
      return navigator.mediaDevices.getUserMedia({ audio: microphoneConstraints(id) });
    }));
  } catch (err) {
    abandonContext();
    throw new CallSetupError(microphoneRefusal(err));
  }

  let source: MediaStreamAudioSourceNode;
  let capture: AudioWorkletNode;
  let silence: GainNode;
  let speaker: GainNode;
  try {
    if (closed) stream.getTracks().forEach(track => track.stop());
    signal?.throwIfAborted();
    acquired = stream;
    stage?.('audio worklet');
    await context.audioWorklet.addModule(captureWorkletUrl());
    signal?.throwIfAborted();
    stage?.('audio playback');
    await context.resume();
    signal?.throwIfAborted();
    source = context.createMediaStreamSource(stream);
    capture = new AudioWorkletNode(context, CAPTURE_WORKLET_NAME, { numberOfInputs: 2 });
    capture.port.onmessage = (event: MessageEvent<[Float32Array, Float32Array]>) => onFrame(...event.data);
    silence = context.createGain();
    silence.gain.value = 0;
    source.connect(capture);
    capture.connect(silence);
    silence.connect(context.destination);
    speaker = context.createGain();
    speaker.connect(context.destination);
    speaker.connect(capture, 0, 1);
  } catch (err) {
    abandonContext();
    throw new CallSetupError(microphoneRefusal(err));
  }

  signal?.removeEventListener('abort', abandonContext);
  let playback: Playback = PLAYBACK_START;
  const queued = new Set<AudioBufferSourceNode>();

  const audible = new Map<AudioBufferSourceNode, number | undefined>();
  const watch = playbackWatch(context, () => onFailure?.('Audio playback stalled. Start the call again.'));

  const clock = new ReplyPlayback();
  function stopPlayback() {
    watch.stop();
    audible.clear();
    const at = context.currentTime;
    if (queued.size) console.debug('[Voice] Playback cut', at, queued.size);
    const silent = at + CUT_FADE_SECONDS;
    speaker.gain.cancelScheduledValues(at);
    speaker.gain.setValueAtTime(speaker.gain.value, at);
    speaker.gain.linearRampToValueAtTime(0, silent);
    speaker.gain.setValueAtTime(1, silent);
    for (const node of queued) {
      try {
        node.stop(silent);
      } catch {
      }
    }
    queued.clear();
    playback = restartPlayback(playback);
    return clock.stop(at);
  }

  return {
    note,
    play(pcm: ArrayBuffer, reply?: number): void {
      const samples = pcm16ToFloat(pcm);
      if (samples.length === 0) return;
      const buffer = context.createBuffer(CHANNELS, samples.length, SAMPLE_RATE_HZ);
      buffer.copyToChannel(samples, 0);
      const node = context.createBufferSource();
      node.buffer = buffer;
      node.connect(speaker);
      const seconds = pcm16DurationSeconds(pcm.byteLength);
      const placed = placeChunk(playback, context.currentTime, seconds);
      playback = placed.playback;
      // INVARIANT: Voice reply diagnostics in docs/temporary-measures.md report only playback clocks and queue depth.
      if (!queued.size) console.debug('[Voice] Playback scheduled', context.currentTime, placed.startAt);
      const finished = reply === undefined ? undefined : clock.schedule(reply, placed.startAt, seconds);
      node.onended = () => {
        finished?.();
        audible.delete(node);
        if (queued.delete(node) && !queued.size) console.debug('[Voice] Playback drained', context.currentTime);
        if (!queued.size) watch.stop();
        node.disconnect();
      };
      queued.add(node);
      if (frameEnergy(samples) > 0.001) audible.set(node, reply);
      watch.start();
      node.start(placed.startAt);
    },
    stopPlayback,
    isPlaying: (reply) => reply === undefined ? audible.size > 0 : Array.from(audible.values()).includes(reply),
    playbackGaps: () => ({ count: playback.gaps, seconds: playback.silentSeconds }),
    async close(): Promise<void> {
      stopPlayback();
      capture.port.onmessage = null;
      source.disconnect();
      capture.disconnect();
      silence.disconnect();
      speaker.disconnect();
      stream.getTracks().forEach((track) => track.stop());
      if (primed === context) {
        primed = null;
        primedTaken = false;
      }
      await context.close();
    },
  };
}

async function mintSocketTicket(threadId: string, signal?: AbortSignal): Promise<string> {
  // A slow echo probe cannot veto a call. Diagnose only after a failed upgrade.
  try {
    return await postSocketTicket(threadId, signal);
  } catch (err) {
    if (err instanceof ApiError) throw new CallSetupError(err.reason);
    if (isTransportError(err)) throw new CallSetupError(NO_ROUTE_FOR_A_CALL);
    throw err;
  }
}

function openSocket(threadId: string, ticket: string, handlers: SocketHandlers): CallSocket {
  const socket = new WebSocket(voiceSocketUrl(threadId, ticket));
  socket.binaryType = 'arraybuffer';
  socket.onopen = () => handlers.onOpen();
  socket.onmessage = (event: MessageEvent) => {
    if (typeof event.data === 'string') handlers.onText(event.data);
    else handlers.onAudio(event.data as ArrayBuffer);
  };
  socket.onclose = () => handlers.onClose();

  function forget(): void {
    socket.onopen = null;
    socket.onmessage = null;
    socket.onclose = null;
  }

  return {
    sendText(text: string): void {
      if (socket.readyState === WebSocket.OPEN) socket.send(text);
    },
    sendAudio(pcm: ArrayBuffer): void {
      if (socket.readyState === WebSocket.OPEN) socket.send(pcm);
    },
    close(): void {
      forget();
      socket.close();
    },
  };
}

export const browserPorts: CallPorts = {
  prime: primeContext,
  release: releaseContext,
  openAudio,
  mintSocketTicket,
  openSocket,
  probeUpgrade,
};
