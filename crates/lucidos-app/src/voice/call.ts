import {
  SPEECH_GATE_DEFAULTS,
  SPEECH_GATE_SHUT,
  type SpeechGateSettings,
  type SpeechGateState,
  classifyCapture,
  frameEnergy,
  stepSpeechGate,
} from './speechGate';
import {
  CALL_IDLE,
  type CallEffect,
  type CallInput,
  type CallState,
  type CallerUtterance,
  LANDING_BOUND_MS,
  WORDS_BOUND_MS,
  hearsTheCaller,
  isLive,
  stepCall,
} from './callState';
import { echoLevelLog } from './echoLevelLog';
import { followCaptions } from './captions';
import { type ClientControl, parseServerFrame } from './frames';
import { CAPTURE_FRAME_SAMPLES, SAMPLE_RATE_HZ, floatToPcm16 } from './pcm';
import type { AudioDevice, CallPorts, CallSocket } from './ports';
import { CALL_REFUSED, CallSetupError, NO_ROUTE_FOR_A_CALL, setupRefusal } from './refusals';
import { errorDetail } from '../utils/errorDetail';
import { sourceGeneration } from '../utils/restoreSourceGeneration';
import { inRun, onRunEnd, runSignal, runTimeout } from '../store/workspaceRun';

export const PREROLL_FRAMES_MAX = 200;

export const ONSET_RUNS_HELD = 3;

export const CAPTURE_FRAME_MS = (CAPTURE_FRAME_SAMPLES / SAMPLE_RATE_HZ) * 1_000;

export const CUT_LOUD_FRAMES = 5;

export const PENDING_CUT_FRAMES_MAX = 12;

interface PendingCut {
  loud: number;
  frames: number;
  held: ArrayBuffer[];
}

function utteranceBound(at: CallerUtterance): number | null {
  switch (at) {
    case 'landing':
      return LANDING_BOUND_MS;
    case 'transcribed':
      return WORDS_BOUND_MS;
    case 'none':
    case 'live':
      return null;
  }
}

export interface CallRunner {
  prime(): void;
  release(): void;
  press(threadId: string): void;
  leave(): void;
}

export interface CallRunnerOptions {
  ports: CallPorts;
  onState(state: CallState): void;
  onProblem(message: string): void;
  microphone?: () => string | null;
  speechGate?: SpeechGateSettings;
}

export function createCallRunner(options: CallRunnerOptions): CallRunner {
  let state: CallState = CALL_IDLE;
  let socket: CallSocket | null = null;
  let audio: AudioDevice | null = null;
  let levels: ReturnType<typeof echoLevelLog> | undefined;
  let captions: ReturnType<typeof followCaptions> | undefined;
  let classifier: ReturnType<typeof classifyCapture> | undefined;
  let gate: SpeechGateState = SPEECH_GATE_SHUT;
  let quietFrames = Infinity;
  let reply = 1;
  let cut = false;
  let awaitingQuiet: number | null = null;
  let pendingCut: PendingCut | null = null;
  let held: { count: number; at: CallerUtterance } | null = null;
  let holdTimer: ReturnType<typeof setTimeout> | null = null;
  let preroll: ArrayBuffer[] = [];
  let onset: ArrayBuffer[] = [];
  const gateSettings = options.speechGate ?? SPEECH_GATE_DEFAULTS;
  const onsetFramesMax = gateSettings.framesToOpen * ONSET_RUNS_HELD;
  let handshook = false;
  let generation = 0;
  let deadline: ReturnType<typeof setTimeout> | undefined;
  let setup: AbortController | undefined;
  let stopOnEnd: (() => void) | undefined;

  function input(next: CallInput): void {
    if ((next.kind === 'toggle' || next.kind === 'leave') && isLive(state.phase)) classifier?.flush();
    const step = stepCall(state, next);
    if (next.kind === 'cut') {
      const sent = step.effects.some(effect => effect.kind === 'send' && effect.control.type === 'barge_in');
      const stopped = step.effects.some(effect => effect.kind === 'stop-playback');
      levels?.event('sustained', sent ? 'barge_in' : stopped ? 'local' : 'none');
    }
    state = step.state;
    options.onState(state);
    holdTheUtterance();
    for (const effect of step.effects) perform(effect);
  }

  function holdTheUtterance(): void {
    const at = state.utterance;
    const bound = isLive(state.phase) ? utteranceBound(at) : null;
    if (bound === null) {
      dropTheHold();
      return;
    }
    if (held && held.count === state.utteranceCount && held.at === at) return;
    dropTheHold();
    held = { count: state.utteranceCount, at };
    const mine = generation;
    holdTimer = runTimeout(() => {
      holdTimer = null;
      held = null;
      if (mine === generation) input({ kind: 'utterance-timeout' });
    }, bound);
  }

  function dropTheHold(): void {
    if (holdTimer !== null) clearTimeout(holdTimer);
    holdTimer = null;
    held = null;
  }

  function perform(effect: CallEffect): void {
    switch (effect.kind) {
      case 'open':
        void open(effect.threadId);
        return;
      case 'send':
        if (effect.control.type === 'hang_up') {
          settleTheCut(false);
          deadline = runTimeout(() => input({ kind: 'socket-closed' }), 5000);
        }
        if (effect.control.type === 'barge_in') {
          cut = true;
          awaitingQuiet = reply;
          socket?.sendText(JSON.stringify({ ...effect.control, reply }));
        } else if (effect.control.type === 'caller_started_speaking') {
          const overReply = !cut && audio?.isPlaying(reply) === true ? { over_reply: reply } : {};
          socket?.sendText(JSON.stringify({ ...effect.control, ...overReply }));
        } else {
          socket?.sendText(JSON.stringify(effect.control));
        }
        return;
      case 'stop-playback':
        captions?.cancel();
        for (const stopped of audio?.stopPlayback() || []) {
          const control: ClientControl = { type: 'playback_stopped', ...stopped };
          socket?.sendText(JSON.stringify(control));
        }
        return;
      case 'hold-cut':
        levels?.event('armed');
        pendingCut = { loud: gateSettings.framesToOpen, frames: gateSettings.framesToOpen, held: [] };
        return;
      case 'flush-audio':
        flushPreroll();
        return;
      case 'report':
        options.onProblem(effect.message);
        return;
      case 'teardown':
        teardown();
        return;
    }
  }

  function releaseDevice(device: AudioDevice): void {
    void inRun(device.close()).catch((err: unknown) => {
      options.onProblem(`The microphone could not be released: ${errorDetail(err)}`);
    });
  }

  function reportPlaybackGaps(device: AudioDevice): void {
    const gaps = device.playbackGaps();
    if (gaps.count === 0) return;
    console.warn(
      `[Voice] The speaker ran dry ${gaps.count} times, silent for ${gaps.seconds.toFixed(2)}s mid-reply.`,
    );
  }

  async function open(threadId: string): Promise<void> {
    const mine = ++generation;
    const log = levels = echoLevelLog(CAPTURE_FRAME_MS);
    log.event('reply', reply);
    const controller = new AbortController();
    setup = controller;
    stopOnEnd = onRunEnd(() => {
      teardown();
      state = CALL_IDLE;
    });
    let stage = 'microphone';
    deadline = runTimeout(() => {
      if (mine === generation) input({ kind: 'failed', message: `Timed out waiting for the ${stage}. Try calling again.` });
    }, 60_000);
    const pressedGeneration = sourceGeneration();
    const checkRestore = () => {
      if (sourceGeneration() !== pressedGeneration) {
        throw new CallSetupError('Workspace restored; start a new call after reviewing retained work.');
      }
    };
    let device: AudioDevice;
    try {
      classifier = classifyCapture(captured, CAPTURE_FRAME_MS, gateSettings, active => {
        const control: ClientControl = { type: 'capture_window', active };
        socket?.sendText(JSON.stringify(control));
      });
      device = await options.ports.openAudio(
        (mic, speaker) => {
          if (mine !== generation) return;
          log.raw(mic, speaker);
          if (hearsTheCaller(state.phase)) classifier?.capture(mic, speaker);
          log.endFrame();
        },
        options.microphone?.() ?? null,
        (message) => {
          if (mine === generation) input({ kind: 'failed', message });
        },
        controller.signal,
        (step) => { stage = step; },
        message => { if (mine === generation) options.onProblem(message); },
        event => { if (mine === generation) log.event(event); },
      );
    } catch (err) {
      if (mine === generation) {
        options.ports.release();
        input({ kind: 'failed', message: setupRefusal(err) });
      }
      return;
    }
    if (mine !== generation) {
      releaseDevice(device);
      return;
    }
    audio = device;
    if (device.captionClock) {
      captions = followCaptions(
        device.captionClock,
        (text, eventId) => input({ kind: 'caption', text, eventId }),
        () => input({ kind: 'captions-drained' }),
      );
    }
    for (const note of device.notes) options.onProblem(note);
    let ticket: string;
    try {
      checkRestore();
      stage = 'socket ticket';
      ticket = await options.ports.mintSocketTicket(threadId, controller.signal);
      checkRestore();
    } catch (err) {
      if (mine === generation) input({ kind: 'failed', message: setupRefusal(err) });
      return;
    }
    if (mine !== generation) return;
    handshook = false;
    try {
      stage = 'voice socket';
      socket = options.ports.openSocket(threadId, ticket, {
        onOpen: () => {
          if (mine !== generation) return;
          handshook = true;
          stage = 'voice service';
        },
        onText: (text) => {
          if (mine !== generation) return;
          const frame = parseServerFrame(text);
          if (!frame) return;
          if (frame.type === 'session_started' && state.phase === 'connecting') clearTimeout(deadline);
          if (frame.type === 'talker_turn_ended') {
            const ended = reply++;
            log.event('reply', reply);
            cut = false;
            if (captions) {
              input({ kind: 'talker-ended' });
              captions.end(ended, frame.split_after_ms);
              return;
            }
          }
          if (frame.type === 'interrupted') cut = true;
          if (frame.type === 'talker_transcript') {
            if (cut || state.phase === 'ending') return;
            if (captions) {
              if (!frame.text) return;
              input({ kind: 'talker-started' });
              captions.add(reply, frame);
              return;
            }
          }
          input({ kind: 'frame', frame });
        },
        onAudio: (pcm) => {
          if (mine !== generation || cut) return;
          audio?.play(pcm, reply);
        },
        onClose: () => {
          if (mine !== generation) return;
          if (handshook) {
            if (state.phase === 'connecting' && !state.note) {
              input({ kind: 'failed', message: 'The voice service disconnected during setup. Try calling again.' });
              return;
            }
            input({ kind: 'socket-closed' });
            return;
          }
          input({ kind: 'refused' });
          void explainRefusal(generation);
        },
      });
    } catch (err) {
      input({ kind: 'failed', message: setupRefusal(err) });
    }
  }

  async function explainRefusal(mine: number): Promise<void> {
    const carried = await options.ports.probeUpgrade().catch(() => true);
    if (mine !== generation) return;
    options.onProblem(carried ? CALL_REFUSED : NO_ROUTE_FOR_A_CALL);
  }

  function captured(samples: Float32Array | null): SpeechGateState {
    if (!hearsTheCaller(state.phase)) return gate;
    const rms = samples ? frameEnergy(samples) : 0;
    levels?.event('classified', rms);
    const wasOpen = gate.open;
    gate = stepSpeechGate(gate, rms, gateSettings);
    if (pendingCut) {
      pendingCut.frames++;
      if (rms >= gateSettings.threshold) pendingCut.loud++;
      if (pendingCut.loud >= CUT_LOUD_FRAMES) settleTheCut(true);
      else if (!gate.open || pendingCut.frames >= PENDING_CUT_FRAMES_MAX) settleTheCut(false);
    }
    if (gate.open !== wasOpen) {
      levels?.event(gate.open ? 'open' : 'close');
      if (!gate.open && awaitingQuiet !== null) {
        const control: ClientControl = { type: 'cut_quiet', reply: awaitingQuiet };
        socket?.sendText(JSON.stringify(control));
        awaitingQuiet = null;
      }
      const quietMs = quietFrames * CAPTURE_FRAME_MS;
      quietFrames = 0;
      const playing = audio?.isPlaying() === true;
      const currentAudio = playing && !cut && audio?.isPlaying(reply) === true;
      input({ kind: 'speech', open: gate.open, quietMs, playing, currentAudio });
    } else if (!gate.open) {
      quietFrames++;
    }
    if (samples) route(floatToPcm16(samples));
    return gate;
  }

  function settleTheCut(sustained: boolean): void {
    if (pendingCut && !sustained) levels?.event('dropped');
    const waiting = pendingCut?.held ?? [];
    pendingCut = null;
    if (sustained) {
      const playing = audio?.isPlaying() === true;
      const currentAudio = playing && !cut && audio?.isPlaying(reply) === true;
      input({ kind: 'cut', playing, currentAudio });
    }
    for (const pcm of waiting) socket?.sendAudio(pcm);
  }

  function route(pcm: ArrayBuffer): void {
    if (!socket || !isLive(state.phase)) {
      if (preroll.length === PREROLL_FRAMES_MAX) preroll.shift();
      preroll.push(pcm);
      return;
    }
    if (pendingCut) {
      pendingCut.held.push(...onset, pcm);
      onset = [];
      return;
    }
    const talkerHeard = state.phase === 'speaking' || audio?.isPlaying() === true;
    if (talkerHeard && !gate.open) {
      if (onset.length === onsetFramesMax) onset.shift();
      onset.push(pcm);
      return;
    }
    if (gate.open) for (const held of onset) socket.sendAudio(held);
    onset = [];
    socket.sendAudio(pcm);
  }

  function flushPreroll(): void {
    const waiting = preroll;
    preroll = [];
    for (const pcm of waiting) socket?.sendAudio(pcm);
  }

  function teardown(): void {
    stopOnEnd?.();
    stopOnEnd = undefined;
    generation++;
    if (!runSignal().aborted) levels?.flush();
    levels = undefined;
    clearTimeout(deadline);
    setup?.abort();
    setup = undefined;
    dropTheHold();
    captions?.close();
    captions = undefined;
    classifier = undefined;
    gate = SPEECH_GATE_SHUT;
    quietFrames = Infinity;
    cut = false;
    reply = 1;
    awaitingQuiet = null;
    pendingCut = null;
    preroll = [];
    onset = [];
    handshook = false;
    socket?.close();
    socket = null;
    const device = audio;
    audio = null;
    if (device) {
      reportPlaybackGaps(device);
      releaseDevice(device);
    }
  }

  return {
    prime(): void {
      options.ports.prime();
    },
    release(): void {
      options.ports.release();
    },
    press(threadId: string): void {
      if (state.phase === 'idle') options.ports.prime();
      input({ kind: 'toggle', threadId });
    },
    leave(): void {
      input({ kind: 'leave' });
    },
  };
}
