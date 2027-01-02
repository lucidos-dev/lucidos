import { currentReactionSounds } from '../store/actions/preferences';
import type { ReactionCue } from '../store/reactions';
import { voiceCall } from '../store/voiceCall';
import { audioContextCtor } from './audioContext';
import { pageState } from '../store/workspaceState';
import { pageTimeout } from '../store/workspaceRun';

interface Glide {
  hz: number[];
  at?: number;
  seconds: number;
  gain: number;
}

const SWOOP: Record<ReactionCue, Glide[]> = {
  own: [
    { hz: [520, 640, 1750], seconds: 0.13, gain: 0.09 },
    { hz: [1500, 2300], at: 0.12, seconds: 0.045, gain: 0.05 },
  ],
  arrival: [
    { hz: [1500, 900, 620], seconds: 0.12, gain: 0.08 },
    { hz: [700, 1700], at: 0.12, seconds: 0.09, gain: 0.08 },
  ],
  removed: [{ hz: [1300, 480], seconds: 0.1, gain: 0.05 }],
};

export const UNLOCK_GRACE_MS = 150;
export const REST_AFTER_MS = 2000;
const CURVE_POINTS = 64;
const NEAR_SILENCE = 0.0001;
const START_DELAY_S = 0.005;
const FIRST_GESTURES = ['pointerup', 'keydown'];

const context = pageState<AudioContext | null>(null);
const restTimer = pageState<ReturnType<typeof setTimeout> | undefined>(undefined);
const playedThisFrame = pageState(false);

function maySound(): boolean {
  return currentReactionSounds()
    && document.visibilityState === 'visible'
    && voiceCall.peek().phase === 'idle';
}

function openContext(): AudioContext | null {
  if (context.current && context.current.state !== 'closed') return context.current;
  const Ctor = audioContextCtor();
  if (!Ctor) return null;
  try {
    context.current = new Ctor();
  } catch {
    context.current = null;
  }
  return context.current;
}

async function runningContext(): Promise<AudioContext | null> {
  const audio = openContext();
  if (!audio) return null;
  clearTimeout(restTimer.current);
  restTimer.current = pageTimeout(() => { void audio.suspend().catch(() => undefined); }, REST_AFTER_MS);
  if (audio.state !== 'running') {
    await Promise.race([
      audio.resume().catch(() => undefined),
      new Promise<void>(resolve => pageTimeout(resolve, UNLOCK_GRACE_MS)),
    ]);
  }
  return audio.state === 'running' ? audio : null;
}

function pitchCurve(hz: number[]): Float32Array<ArrayBuffer> {
  const curve = new Float32Array(CURVE_POINTS);
  for (let i = 0; i < CURVE_POINTS; i++) {
    const along = i / (CURVE_POINTS - 1) * (hz.length - 1);
    const from = Math.min(hz.length - 2, Math.floor(along));
    curve[i] = hz[from] * (hz[from + 1] / hz[from]) ** (along - from);
  }
  return curve;
}

function glide(audio: AudioContext, { hz, at = 0, seconds, gain }: Glide): void {
  const tone = audio.createOscillator();
  const volume = audio.createGain();
  const start = audio.currentTime + at + START_DELAY_S;
  tone.frequency.setValueCurveAtTime(pitchCurve(hz), start, seconds);
  volume.gain.setValueAtTime(NEAR_SILENCE, start);
  volume.gain.exponentialRampToValueAtTime(gain, start + Math.min(0.012, seconds / 4));
  volume.gain.setValueAtTime(gain, start + seconds * 0.45);
  volume.gain.exponentialRampToValueAtTime(NEAR_SILENCE, start + seconds);
  tone.connect(volume).connect(audio.destination);
  tone.start(start);
  tone.stop(start + seconds + 0.02);
}

export async function playReactionSound(cue: ReactionCue): Promise<void> {
  if (playedThisFrame.current || !maySound()) return;
  playedThisFrame.current = true;
  requestAnimationFrame(() => { playedThisFrame.current = false; });
  const audio = await runningContext();
  if (!audio || !maySound()) return;
  for (const note of SWOOP[cue]) glide(audio, note);
}

export function unlockReactionSoundOnFirstGesture(): () => void {
  const stop = () => {
    for (const gesture of FIRST_GESTURES) document.removeEventListener(gesture, unlock, true);
  };
  const unlock = () => {
    if (!maySound()) return;
    void runningContext().then(audio => { if (audio) stop(); });
  };
  for (const gesture of FIRST_GESTURES) document.addEventListener(gesture, unlock, true);
  return stop;
}
