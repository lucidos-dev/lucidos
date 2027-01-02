import { ApiError, isTransportError, mintSocketTicket as postSocketTicket } from '../api/client';
import { CAPTURE_WORKLET_NAME, captureWorkletUrl } from './captureWorklet';
import { microphoneConstraints, openWithFallback } from './microphone';
import { AUDIBLE_FRAME_ENERGY, frameEnergy } from './speechGate';
import { CHANNELS, SAMPLE_RATE_HZ, pcm16DurationSeconds, pcm16ToFloat } from './pcm';
import {
  CallSetupError,
  NO_MICROPHONE_API,
  NO_ROUTE_FOR_A_CALL,
  NO_WEB_AUDIO,
  PLAYBACK_FALLBACK,
  microphoneRefusal,
  wrongAudioRate,
} from './refusals';
import { PLAYBACK_START, type Playback, placeChunk, restartPlayback } from './schedule';
import { audioContextCtor } from '../utils/audioContext';
import { voiceSocketUrl } from '../utils/socketUrl';
import { probeUpgrade } from '../utils/socketProbe';
import { workspaceState } from '../store/workspaceState';
import { closeWithRun, onRunEnd, runInterval, runTimeout, whileRun } from '../store/workspaceRun';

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

const SILENCE_WINDOW_SAMPLES = SAMPLE_RATE_HZ / 1000;

export interface ChunkSpeechBounds {
  speech: boolean;
  leadingSilence: number;
  trailingSilence: number;
}

export function chunkSpeechBounds(samples: Float32Array): ChunkSpeechBounds {
  const seconds = samples.length / SAMPLE_RATE_HZ;
  if (samples.length === 0 || frameEnergy(samples) <= AUDIBLE_FRAME_ENERGY) {
    return { speech: false, leadingSilence: seconds, trailingSilence: seconds };
  }
  let firstAudible = -1;
  let lastAudibleEnd = 0;
  for (let pos = 0; pos < samples.length; pos += SILENCE_WINDOW_SAMPLES) {
    const end = Math.min(samples.length, pos + SILENCE_WINDOW_SAMPLES);
    if (frameEnergy(samples.subarray(pos, end)) > AUDIBLE_FRAME_ENERGY) {
      if (firstAudible === -1) firstAudible = pos;
      lastAudibleEnd = end;
    }
  }
  if (firstAudible === -1) {
    return { speech: false, leadingSilence: seconds, trailingSilence: seconds };
  }
  return {
    speech: true,
    leadingSilence: firstAudible / SAMPLE_RATE_HZ,
    trailingSilence: (samples.length - lastAudibleEnd) / SAMPLE_RATE_HZ,
  };
}

interface ScheduledChunk {
  offset: number;
  start: number;
  seconds: number;
  speech: boolean;
  leadingSilence: number;
  trailingSilence: number;
  reply: number;
  owner: ScheduledReply;
}

interface ScheduledReply {
  total: number;
  scheduled: number;
  origin?: number;
  end?: number;
  chunks: Set<ScheduledChunk>;
  segments: ScheduledChunk[];
}

export class ReplyPlayback {
  private scheduled = new Map<number, ScheduledReply>();

  private row(reply: number): ScheduledReply {
    const existing = this.scheduled.get(reply);
    if (existing) return existing;
    for (const [id, prior] of this.scheduled) {
      if (id < reply && !prior.chunks.size) this.scheduled.delete(id);
    }
    const row: ScheduledReply = { total: 0, scheduled: 0, chunks: new Set(), segments: [] };
    this.scheduled.set(reply, row);
    return row;
  }

  skip(reply: number, seconds: number): void {
    this.row(reply).total += seconds;
  }

  origin(reply: number): number | undefined {
    return this.scheduled.get(reply)?.origin;
  }

  endsAt(reply: number): number | undefined {
    const row = this.scheduled.get(reply);
    return row?.chunks.size ? row.end : undefined;
  }

  at(reply: number, offsetSeconds: number, now: number): number | undefined {
    const row = this.scheduled.get(reply);
    if (!row || row.segments.length === 0) return undefined;
    const target = Math.max(0, offsetSeconds);
    for (const seg of row.segments) {
      if (target < seg.offset + seg.seconds) {
        return seg.start + Math.max(0, target - seg.offset);
      }
    }
    if (row.chunks.size > 0 && row.end !== undefined && row.end > now) {
      const last = row.segments[row.segments.length - 1];
      return last.start + (target - last.offset);
    }
    return undefined;
  }

  handOff(
    from: number,
    to: number,
    splitAfterSeconds: number,
    lastCaptionOffsetSeconds?: number,
  ): boolean {
    const prev = this.scheduled.get(from);
    if (!prev || prev.segments.length < 2 || this.scheduled.has(to) || splitAfterSeconds <= 0) {
      return false;
    }
    let hadSpeechBefore = false;
    let silentRun = 0;
    let silentStartOffset = 0;
    let splitIndex = -1;
    let splitSilentStart = 0;
    for (let i = 0; i < prev.segments.length; i++) {
      const seg = prev.segments[i];
      if (i > 0) {
        const prior = prev.segments[i - 1];
        const gap = Math.max(0, seg.start - (prior.start + prior.seconds));
        if (gap > 0) {
          if (silentRun === 0) silentStartOffset = seg.offset;
          silentRun += gap;
        }
      }
      if (!seg.speech) {
        if (silentRun === 0) silentStartOffset = seg.offset;
        silentRun += seg.seconds;
      } else {
        if (seg.leadingSilence > 0) {
          if (silentRun === 0) silentStartOffset = seg.offset;
          silentRun += seg.leadingSilence;
        }
        if (hadSpeechBefore && silentRun + 1e-6 >= splitAfterSeconds) {
          splitIndex = i;
          splitSilentStart = silentStartOffset;
        }
        hadSpeechBefore = true;
        silentRun = seg.trailingSilence;
        silentStartOffset = seg.offset + seg.seconds - seg.trailingSilence;
      }
    }
    if (splitIndex === -1) return false;
    if (lastCaptionOffsetSeconds !== undefined && lastCaptionOffsetSeconds >= splitSilentStart) {
      return false;
    }
    const moved = prev.segments.splice(splitIndex);
    const next = this.row(to);
    for (let i = 0; i < moved.length; i++) {
      const seg = moved[i];
      prev.total = Math.max(0, prev.total - seg.seconds);
      prev.scheduled = Math.max(0, prev.scheduled - seg.seconds);
      if (i === 0 && seg.leadingSilence > 0 && seg.leadingSilence < seg.seconds) {
        seg.start += seg.leadingSilence;
        seg.seconds -= seg.leadingSilence;
        seg.leadingSilence = 0;
      }
      const wasQueued = prev.chunks.delete(seg);
      seg.offset = next.scheduled;
      seg.reply = to;
      seg.owner = next;
      next.origin ??= seg.start;
      next.end = seg.start + seg.seconds;
      next.total += seg.seconds;
      next.scheduled += seg.seconds;
      if (wasQueued) next.chunks.add(seg);
      next.segments.push(seg);
    }
    const lastPrev = prev.segments[prev.segments.length - 1];
    prev.end = lastPrev ? lastPrev.start + lastPrev.seconds : undefined;
    return true;
  }

  schedule(
    reply: number,
    start: number,
    seconds: number,
    speech = true,
    leadingSilence = 0,
    trailingSilence = 0,
  ): { done: () => void; reply: () => number } {
    const row = this.row(reply);
    const chunk: ScheduledChunk = {
      offset: row.scheduled,
      start,
      seconds,
      speech,
      leadingSilence: speech ? leadingSilence : seconds,
      trailingSilence: speech ? trailingSilence : seconds,
      reply,
      owner: row,
    };
    row.origin ??= start;
    row.end = start + seconds;
    row.total += seconds;
    row.scheduled += seconds;
    row.chunks.add(chunk);
    row.segments.push(chunk);
    return {
      done: () => { chunk.owner.chunks.delete(chunk); },
      reply: () => chunk.reply,
    };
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

export interface CaptionClock {
  now(): number;
  origin(reply: number): number | undefined;
  at(reply: number, offsetSeconds: number): number | undefined;
  endsAt(reply: number): number | undefined;
  handOff?(from: number, to: number, splitAfterSeconds: number, lastCaptionOffsetSeconds?: number): boolean;
  subscribe(changed: (reply: number) => void): () => void;
}

export interface AudioDevice {
  notes: string[];
  captionClock?: CaptionClock;
  play(pcm: ArrayBuffer, reply: number): void;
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
    onNotice?: (message: string) => void,
    onPlayback?: (event: PlaybackEvent) => void,
  ): Promise<AudioDevice>;
  mintSocketTicket(threadId: string, signal?: AbortSignal): Promise<string>;
  openSocket(threadId: string, ticket: string, handlers: SocketHandlers): CallSocket;
  probeUpgrade(): Promise<boolean>;
}

const CUT_FADE_SECONDS = 0.015;

const primed = workspaceState<AudioContext | null>(() => null);

const primedTaken = workspaceState(() => false);

function primeContext(): void {
  const Ctor = audioContextCtor();
  if (!Ctor) return;
  if (!primed.current || primedTaken.current || primed.current.state === 'closed') {
    primed.current = new Ctor({ sampleRate: SAMPLE_RATE_HZ });
    primedTaken.current = false;
  }
  onRunEnd(releaseContext);
  void primed.current.resume().catch(() => undefined);
}

function releaseContext(): void {
  if (primedTaken.current || !primed.current) return;
  const context = primed.current;
  primed.current = null;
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
    timer = runTimeout(check, 750);
  }
  return {
    start() {
      if (timer !== null) return;
      previous = context.currentTime;
      attempted = false;
      timer = runTimeout(check, 750);
    },
    stop() {
      if (timer !== null) clearTimeout(timer);
      timer = null;
    },
  };
}

export type PlaybackEvent = 'element' | 'context' | 'drain';

async function attachElement(
  context: AudioContext,
  speaker: GainNode,
  signal: AbortSignal | undefined,
  active: () => boolean,
  fallback: (startup: boolean) => void,
) {
  let destination: MediaStreamAudioDestinationNode | undefined;
  let connected = false;
  let element: HTMLAudioElement | undefined;
  let bound: ReturnType<typeof setTimeout> | undefined;
  let watch: ReturnType<typeof setInterval> | undefined;
  let disposed = false;
  let starting = true;
  let settle!: (playing: boolean) => void;
  const ready = new Promise<boolean>(resolve => { settle = resolve; });

  function dispose() {
    if (disposed) return;
    disposed = true;
    clearTimeout(bound);
    clearInterval(watch);
    signal?.removeEventListener('abort', dispose);
    settle(false);
    if (element) {
      element.onpause = element.onerror = null;
      element.pause();
      element.srcObject = null;
      element.remove();
    }
    if (destination) {
      if (connected) speaker.disconnect(destination);
      destination.stream.getTracks().forEach(track => track.stop());
    }
  }

  function failed() {
    if (disposed) return;
    dispose();
    fallback(starting);
  }

  signal?.addEventListener('abort', dispose, { once: true });
  try {
    destination = context.createMediaStreamDestination();
    speaker.connect(destination);
    connected = true;
    element = document.createElement('audio');
    element.hidden = true;
    element.autoplay = true;
    element.setAttribute('playsinline', '');
    element.onpause = element.onerror = failed;
    element.srcObject = destination.stream;
    document.body.append(element);
    bound = runTimeout(failed, 1000);
    void element.play().then(() => settle(true), failed);
  } catch {
    failed();
  }
  const playing = await ready;
  clearTimeout(bound);
  if (!playing || disposed || !element) return;
  starting = false;
  const audio = element;
  let previous = audio.currentTime;
  let stalled = false;
  let scheduled = false;
  let wasActive = false;
  watch = runInterval(() => {
    const busy = scheduled || active();
    scheduled = false;
    const stopped = audio.currentTime <= previous;
    if (stopped && stalled && (busy || wasActive)) failed();
    stalled = stopped;
    wasActive = busy;
    previous = audio.currentTime;
  }, 250);
  return { dispose, scheduled() { scheduled = true; } };
}

async function openAudio(
  onFrame: (samples: Float32Array, speaker?: Float32Array) => void,
  deviceId: string | null,
  onFailure?: (message: string) => void,
  signal?: AbortSignal,
  stage?: (step: string) => void,
  onNotice?: (message: string) => void,
  onPlayback?: (event: PlaybackEvent) => void,
): Promise<AudioDevice> {
  // INVARIANT: Voice echo loudness log and playback sink switch in docs/temporary-measures.md. Never persist this choice.
  const useElement = (globalThis as { lucidosVoicePlaybackSink?: string }).lucidosVoicePlaybackSink === 'element';
  const Ctor = audioContextCtor();
  if (!Ctor) throw new CallSetupError(NO_WEB_AUDIO);
  if (!navigator.mediaDevices?.getUserMedia) throw new CallSetupError(NO_MICROPHONE_API);

  let context: AudioContext;
  if (primedTaken.current) {
    context = new Ctor({ sampleRate: SAMPLE_RATE_HZ });
  } else {
    if (!primed.current || primed.current.state === 'closed') primed.current = new Ctor({ sampleRate: SAMPLE_RATE_HZ });
    context = primed.current;
    primedTaken.current = true;
  }

  let acquired: MediaStream | undefined;
  let closed = false;
  function abandonContext(): void {
    if (closed) return;
    closed = true;
    signal?.removeEventListener('abort', abandonContext);
    acquired?.getTracks().forEach(track => track.stop());
    if (primed.current === context) {
      primed.current = null;
      primedTaken.current = false;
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

  const notes = note ? [note] : [];
  const queued = new Map<AudioBufferSourceNode, () => void>();
  let sink: Awaited<ReturnType<typeof attachElement>>;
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
    speaker.connect(capture, 0, 1);
    const direct = () => {
      speaker.connect(context.destination);
      onPlayback?.('context');
    };
    if (useElement) {
      sink = await attachElement(context, speaker, signal, () => queued.size > 0, startup => {
        direct();
        if (startup) notes.push(PLAYBACK_FALLBACK);
        else onNotice?.(PLAYBACK_FALLBACK);
      });
      signal?.throwIfAborted();
      if (sink) onPlayback?.('element');
    } else direct();
  } catch (err) {
    abandonContext();
    throw new CallSetupError(microphoneRefusal(err));
  }

  signal?.removeEventListener('abort', abandonContext);
  let playback: Playback = PLAYBACK_START;
  const audible = new Map<AudioBufferSourceNode, () => number>();
  const watch = playbackWatch(context, () => onFailure?.('Audio playback stalled. Start the call again.'));
  const clock = new ReplyPlayback();
  let scheduledReply: number | undefined;
  let tailWasSilent = false;
  const captionListeners = new Set<(reply: number) => void>();
  const captionClock: CaptionClock = {
    now: () => context.currentTime,
    origin: reply => clock.origin(reply),
    at: (reply, offsetSeconds) => clock.at(reply, offsetSeconds, context.currentTime),
    endsAt: reply => clock.endsAt(reply),
    handOff: (from, to, splitAfterSeconds, lastCaptionOffsetSeconds) => {
      const moved = clock.handOff(from, to, splitAfterSeconds, lastCaptionOffsetSeconds);
      if (moved) {
        if (scheduledReply === from) scheduledReply = to;
        captionClockChanged(from);
        captionClockChanged(to);
      }
      return moved;
    },
    subscribe: changed => {
      captionListeners.add(changed);
      return () => { captionListeners.delete(changed); };
    },
  };

  function captionClockChanged(reply: number): void {
    for (const changed of captionListeners) changed(reply);
  }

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
    for (const node of queued.keys()) {
      try {
        node.stop(silent);
      } catch {
      }
    }
    if (queued.size) onPlayback?.('drain');
    queued.clear();
    playback = restartPlayback(playback);
    scheduledReply = undefined;
    tailWasSilent = false;
    return clock.stop(at);
  }

  return {
    notes,
    captionClock,
    play(pcm: ArrayBuffer, reply: number): void {
      const samples = pcm16ToFloat(pcm);
      if (samples.length === 0) return;
      const seconds = pcm16DurationSeconds(pcm.byteLength);
      const bounds = chunkSpeechBounds(samples);
      const hasSpeech = bounds.speech;
      const firstSpeech = clock.origin(reply) === undefined;
      if (firstSpeech && !hasSpeech) {
        clock.skip(reply, seconds);
        return;
      }
      const now = context.currentTime;
      const newReply = scheduledReply !== reply;
      if (newReply && !audible.size && queued.size) {
        for (const [node, ended] of queued) {
          node.stop(now);
          ended();
        }
        playback = restartPlayback(playback);
      } else if (playback.cursor <= now && (newReply || tailWasSilent || !hasSpeech)) {
        playback = restartPlayback(playback);
      }
      scheduledReply = reply;
      tailWasSilent = !hasSpeech;
      const placed = placeChunk(playback, now, seconds);
      playback = placed.playback;
      const buffer = context.createBuffer(CHANNELS, samples.length, SAMPLE_RATE_HZ);
      buffer.copyToChannel(samples, 0);
      const node = context.createBufferSource();
      node.buffer = buffer;
      node.connect(speaker);
      // INVARIANT: Voice reply diagnostics in docs/temporary-measures.md report only playback clocks and queue depth.
      if (!queued.size) console.debug('[Voice] Playback scheduled', now, placed.startAt);
      const handle = clock.schedule(
        reply,
        placed.startAt,
        seconds,
        hasSpeech,
        bounds.leadingSilence,
        bounds.trailingSilence,
      );
      const ended = () => {
        node.onended = null;
        node.disconnect();
        if (!queued.delete(node)) return;
        handle.done();
        audible.delete(node);
        if (!queued.size) {
          onPlayback?.('drain');
          console.debug('[Voice] Playback drained', context.currentTime);
          watch.stop();
        }
        const owner = handle.reply();
        if (clock.endsAt(owner) === undefined) captionClockChanged(owner);
      };
      node.onended = ended;
      queued.set(node, ended);
      sink?.scheduled();
      if (hasSpeech) audible.set(node, handle.reply);
      watch.start();
      node.start(placed.startAt);
      captionClockChanged(reply);
    },
    stopPlayback,
    isPlaying: (reply) => reply === undefined
      ? audible.size > 0
      : Array.from(audible.values()).some(owner => owner() === reply),
    playbackGaps: () => ({ count: playback.gaps, seconds: playback.silentSeconds }),
    async close(): Promise<void> {
      stopPlayback();
      capture.port.onmessage = null;
      source.disconnect();
      capture.disconnect();
      silence.disconnect();
      sink?.dispose();
      speaker.disconnect();
      stream.getTracks().forEach((track) => track.stop());
      if (primed.current === context) {
        primed.current = null;
        primedTaken.current = false;
      }
      await context.close();
    },
  };
}

async function mintSocketTicket(threadId: string, signal?: AbortSignal): Promise<string> {
  try {
    return await postSocketTicket(threadId, signal);
  } catch (err) {
    if (err instanceof ApiError) throw new CallSetupError(err.reason);
    if (isTransportError(err)) throw new CallSetupError(NO_ROUTE_FOR_A_CALL);
    throw err;
  }
}

function openSocket(threadId: string, ticket: string, handlers: SocketHandlers): CallSocket {
  const socket = closeWithRun(new WebSocket(voiceSocketUrl(threadId, ticket)));
  socket.binaryType = 'arraybuffer';
  socket.onopen = whileRun(handlers.onOpen);
  socket.onmessage = whileRun((event: MessageEvent) => {
    if (typeof event.data === 'string') handlers.onText(event.data);
    else handlers.onAudio(event.data as ArrayBuffer);
  });
  socket.onclose = whileRun(handlers.onClose);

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
