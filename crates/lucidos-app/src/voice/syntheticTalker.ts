import { SAMPLE_RATE_HZ as rate } from './pcm';
import { pageOwned } from '../store/workspaceState';

export const samples = (ms: number) => Math.round(ms * rate / 1000);

function randomSource(seed: number) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function talker(seed: number, length: number, f0: number, vowels: number[][], steady = false) {
  const random = randomSource(seed);
  const out = new Float32Array(length);
  let i = steady ? 0 : samples(50);
  let phase = 0;
  while (i < length) {
    const duration = steady ? length : samples(120 + 140 * random());
    const vowel = vowels[Math.floor(random() * vowels.length)];
    const pause = random() < 0.25 ? samples(150 + 250 * random()) : samples(20 + 60 * random());
    const radius = Math.exp(-Math.PI * 90 / rate);
    const resonators = vowel.map(hz => ({
      a1: 2 * radius * Math.cos(2 * Math.PI * hz / rate), a2: -radius * radius, y1: 0, y2: 0,
    }));
    const pitch = steady ? f0 : f0 * (0.85 + 0.3 * random());
    for (let k = 0; k < duration && i < length; k++, i++) {
      const angle = Math.PI * k / duration;
      phase += pitch * (steady ? 1 : 1 + 0.1 * Math.sin(2 * angle)) / rate;
      const pulse = Math.floor(phase);
      phase -= pulse;
      const source = pulse + (steady ? 0 : 0.02 * (random() - 0.5));
      let sum = 0;
      for (const f of resonators) {
        const value = source + f.a1 * f.y1 + f.a2 * f.y2;
        f.y2 = f.y1;
        f.y1 = value;
        sum += value;
      }
      out[i] = steady ? sum : sum * Math.sin(angle) ** 0.6;
    }
    i += pause;
  }
  let power = 0;
  let active = 0;
  for (const x of out) {
    if (Math.abs(x) <= 1e-4) continue;
    power += x * x;
    active++;
  }
  const gain = 0.25 / Math.sqrt(power / active);
  return out.map(x => x * gain);
}

export const assistant = pageOwned(talker(7, samples(5200), 115, [[700, 1200], [400, 2000], [300, 900], [550, 1700]]));
export const steadyVowel = pageOwned(talker(7, assistant.length, 115, [[700, 1200]], true));
export const caller = pageOwned(talker(42, samples(3000), 205, [[850, 1600], [350, 2400], [450, 1000], [600, 2100]]));

export type Taps = [delaySamples: number, gain: number][];

export function microphone(reference: Float32Array, start: number, taps: Taps, clean: Float32Array) {
  const mic = clean.slice();
  for (const [delay, gain] of taps) {
    for (let j = 0; j < mic.length; j++) mic[j] += gain * (reference[start + j - delay] ?? 0);
  }
  return mic;
}
