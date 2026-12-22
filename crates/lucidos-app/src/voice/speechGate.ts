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

const REFERENCE_FRAMES = 16;

export function echoFilter() {
  const size = CAPTURE_FRAME_SAMPLES;
  const history = new Float32Array(size * REFERENCE_FRAMES);
  let remaining = 0;
  return (mic: Float32Array, speaker: Float32Array): Float32Array => {
    history.copyWithin(0, size);
    history.set(speaker, history.length - size);
    if (frameEnergy(speaker) > AUDIBLE_FRAME_ENERGY) remaining = history.length;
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

const WINDOW = 8;
const MAX_WINDOW = 16;
const CONFIDENCE = 0.8;
const AMBIGUOUS_MS = 600;

function correlation(a: number[], b: number[]): number {
  const mean = (values: number[]) => values.reduce((sum, x) => sum + x, 0) / values.length;
  const x = mean(a);
  const y = mean(b);
  let aa = 0;
  let bb = 0;
  let ab = 0;
  for (let i = 0; i < a.length; i++) {
    const da = a[i] - x;
    const db = b[i] - y;
    aa += da * da;
    bb += db * db;
    ab += da * db;
  }
  return aa && bb ? ab / Math.sqrt(aa * bb) : 0;
}

function edges(values: number[]): number[] {
  const changes = [];
  for (let i = 1; i < values.length; i++) {
    const delta = values[i] - values[i - 1];
    if (Math.abs(delta) > AUDIBLE_FRAME_ENERGY) changes.push(i * Math.sign(delta));
  }
  return changes;
}

interface Echo {
  delay: number;
  gain: number;
  tolerance: number;
}

interface MixedSpeech {
  audible: boolean[];
}

function mixedSpeech(mic: number[], speaker: number[], gate: SpeechGateSettings): MixedSpeech | undefined {
  const gains = mic.flatMap((x, i) => speaker[i] > AUDIBLE_FRAME_ENERGY ? [x / speaker[i]] : []);
  gains.sort((a, b) => a - b);
  const lowerQuartileGain = gains[Math.floor((gains.length - 1) / 4)];
  const audible = mic.map((x, i) => x * x - (lowerQuartileGain * speaker[i]) ** 2 >= gate.threshold ** 2);
  let run = 0;
  for (const loud of audible) {
    run = loud ? run + 1 : 0;
    if (run >= gate.framesToOpen) return { audible };
  }

  const power = speaker.map(x => x * x);
  const meanPower = power.reduce((sum, x) => sum + x, 0) / power.length;
  const variation = power.reduce((sum, x) => sum + (x - meanPower) ** 2, 0);
  if (!variation) return;
  const gainSquared = power.reduce((sum, x, i) => sum + (x - meanPower) * mic[i] ** 2, 0) / variation;
  if (gainSquared > 0 && mic.every((x, i) => x * x - gainSquared * power[i] >= gate.threshold ** 2)) {
    return { audible: mic.map(() => true) };
  }
}

function classify(mic: number[], reference: number[], gate: SpeechGateSettings): Echo | MixedSpeech | 'speech' | 'wait' {
  const changes = edges(mic);
  const energies = mic.slice(1);
  let ambiguous = false;
  for (let delay = 0; delay < REFERENCE_FRAMES; delay++) {
    const end = reference.length - delay;
    const speaker = reference.slice(end - mic.length, end);
    const modulation = edges(speaker);
    if (modulation.length >= 2) {
      const aligned = speaker.slice(1);
      const start = aligned.findIndex((x, i) => x > AUDIBLE_FRAME_ENERGY || energies[i] >= gate.threshold);
      if (start < 0 || correlation(energies.slice(start), aligned.slice(start)) < CONFIDENCE) continue;
      const mixed = mixedSpeech(energies, aligned, gate);
      if (mixed) return mixed;
      const gain = energies.reduce((a, b) => a + b) / aligned.reduce((a, b) => a + b);
      const tolerance = Math.max(...energies.map((x, i) => Math.abs(x - gain * aligned[i])));
      return { delay, gain, tolerance: tolerance + AUDIBLE_FRAME_ENERGY };
    } else if (modulation.length === 1 && changes.length === 1 && changes[0] === modulation[0]) {
      ambiguous = true;
    }
  }
  return ambiguous ? 'wait' : 'speech';
}

export function classifyCapture(
  deliver: (samples: Float32Array | null) => SpeechGateState,
  frameMs: number,
  gate: SpeechGateSettings,
  markWindow: (active: boolean) => void,
) {
  const clean = echoFilter();
  const silence = new Float32Array(CAPTURE_FRAME_SAMPLES);
  const reference = Array<number>(REFERENCE_FRAMES + WINDOW).fill(0);
  const mic = [0];
  const held: Float32Array[] = [];

  let echo: Echo | undefined;
  let marked = false;

  function deliverFrame(frame: Float32Array | null, last = true) {
    const state = deliver(frame);
    if (last && marked && (state.open || !state.run)) {
      markWindow(false);
      marked = false;
    }
  }

  function release(closing: boolean) {
    if (!held.length) return;
    const result = classify(mic, reference, gate);
    if (!closing && result === 'wait' && held.length < MAX_WINDOW && held.length * frameMs < AMBIGUOUS_MS) return;
    echo = typeof result === 'object' && 'delay' in result ? result : undefined;
    const mixed = typeof result === 'object' && 'audible' in result ? result : undefined;
    held.forEach((frame, i) => {
      const sample = echo || (mixed && !mixed.audible[i]) ? null : frame;
      deliverFrame(sample, i === held.length - 1);
    });
    held.length = 0;
    mic.splice(0, mic.length - (echo ? WINDOW : 1));
    reference.splice(0, reference.length - REFERENCE_FRAMES - WINDOW);
  }

  function capture(samples: Float32Array, speaker?: Float32Array) {
    if (!speaker && !held.length && !reference.some(x => x > AUDIBLE_FRAME_ENERGY)) {
      deliverFrame(samples);
      return;
    }
    const level = speaker ? frameEnergy(speaker) : 0;
    reference.push(level);
    if (held.length < WINDOW) reference.shift();
    const filtered = clean(samples, speaker ?? silence);
    const energy = frameEnergy(filtered);
    if (!held.length) {
      const audible = reference.slice(-REFERENCE_FRAMES).some(x => x > AUDIBLE_FRAME_ENERGY);
      if (audible && echo) {
        const expected = reference[reference.length - 1 - echo.delay] * echo.gain;
        if (Math.abs(energy - expected) <= echo.tolerance) {
          const next = classify([...mic, energy], reference, gate);
          if (typeof next === 'object' && 'delay' in next) {
            echo = next;
            mic.shift();
            mic.push(energy);
            deliverFrame(null);
            return;
          }
        }
      }
      echo = undefined;
      mic.splice(0, mic.length - 1);
      if (!audible || !energy) {
        mic[0] = audible ? energy : 0;
        deliverFrame(audible ? null : samples);
        return;
      }
    }
    if (!marked && energy >= gate.threshold) {
      markWindow(true);
      marked = true;
    }
    mic.push(energy);
    held.push(filtered);
    if (held.length >= WINDOW) release(false);
  }

  return { capture, flush: () => release(true) };
}
