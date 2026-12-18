import { CAPTURE_FRAME_SAMPLES } from './pcm';

export const AUDIBLE_FRAME_ENERGY = 0.001;

export interface SpeechGateSettings {
  threshold: number;
  framesToOpen: number;
  framesToClose: number;
}

export const SPEECH_GATE_DEFAULTS: SpeechGateSettings = {
  threshold: 0.03,
  framesToOpen: 3,
  framesToClose: 8,
};

export interface SpeechGateState {
  open: boolean;
  run: number;
}

export const SPEECH_GATE_SHUT: SpeechGateState = { open: false, run: 0 };

export function frameEnergy(samples: Float32Array): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
  return Math.sqrt(sum / samples.length);
}

export function stepSpeechGate(
  state: SpeechGateState,
  rms: number,
  settings: SpeechGateSettings = SPEECH_GATE_DEFAULTS,
): SpeechGateState {
  const loud = rms >= settings.threshold;
  if (loud === state.open) return state.run === 0 ? state : { open: state.open, run: 0 };
  const run = state.run + 1;
  const needed = state.open ? settings.framesToClose : settings.framesToOpen;
  if (run < needed) return { open: state.open, run };
  return { open: !state.open, run: 0 };
}

export function echoFilter() {
  const size = CAPTURE_FRAME_SAMPLES;
  const history = new Float32Array(size * 16);
  let remaining = 0;
  return (mic: Float32Array, speaker: Float32Array): Float32Array => {
    history.copyWithin(0, size);
    history.set(speaker, history.length - size);
    if (frameEnergy(speaker) > 0.001) remaining = history.length;
    if (!remaining) return mic;
    remaining -= size;
    const rms = frameEnergy(mic);
    if (!rms) return mic;

    let best = 0;
    let offset = 0;
    for (let start = 0; start <= history.length - size; start++) {
      let cross = 0;
      let power = 0;
      for (let i = 0; i < size; i += 13) {
        const sample = history[start + i];
        cross += mic[i] * sample;
        power += sample * sample;
      }
      if (cross * cross > best * power) {
        best = cross * cross / power;
        offset = start;
      }
    }

    let cross = 0;
    let power = 0;
    for (let i = 0; i < size; i++) {
      const sample = history[offset + i];
      cross += mic[i] * sample;
      power += sample * sample;
    }
    if (!power || Math.abs(cross) < 0.55 * rms * Math.sqrt(size * power)) return mic;
    const gain = cross / power;
    return mic.map((x, i) => x - gain * history[offset + i]);
  };
}
