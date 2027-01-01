import { afterAll, expect, it } from 'vitest';
import { liveCall } from './callHarness';
import { CAPTURE_FRAME_SAMPLES as N, floatToPcm16, pcm16ToFloat } from './pcm';
import { frameEnergy, SPEECH_GATE_DEFAULTS } from './speechGate';
import { assistant, caller, microphone, samples, steadyVowel, type Taps } from './syntheticTalker';

// INVARIANT: Remove with the canceller (docs/temporary-measures.md, Voice echo regression witnesses).
const skipRedWitnesses = true;
const maxDelayMs = 600;
const direct = samples(120);
const speaker: Taps = [[direct, 0.5]];
const headset: Taps = [];
const change = samples(2400);
const tail = samples(800);
const end = { type: 'talker_turn_ended' };

interface Path {
  name: string;
  taps: Taps;
  routes?: [start: number, taps: Taps][];
  laterReply?: boolean;
  steady?: boolean;
}

const paths: Path[] = [
  ...[0, 20, 25, 120, 360, maxDelayMs].map((ms): Path => ({ name: `${ms} ms`, taps: [[samples(ms), 0.5]] })),
  ...[0.22, 0.45].map((gain): Path => ({ name: `reflection ${gain}`, taps: [...speaker, [3149, gain]] })),
  { name: '3-path', taps: [[direct, 0.4], [3149, 0.25], [3700, 0.15]] },
  { name: 'loud', taps: [[direct, 0.9]] },
];
const changes: Path[] = [false, true].flatMap(laterReply => {
  const when = laterReply ? 'later reply' : 'mid-reply';
  return [
    { name: `+6 dB ${when}`, taps: speaker, routes: [[change, [[direct, 1]]]], laterReply },
    { name: `to speaker ${when}`, taps: headset, routes: [[change, speaker]], laterReply },
    { name: `to headset ${when}`, taps: speaker, routes: [[change, headset]], laterReply },
  ];
});
const farSpeaker: Taps = [[samples(360), 0.5]];
const delayChanges: Path[] = [
  { name: '120 to 360 ms', taps: speaker, routes: [[change, farSpeaker]] },
  { name: '120 ms, headset, 360 ms', taps: speaker, routes: [[change, headset], [change + samples(400), farSpeaker]] },
];

function tapsAt(path: Path, i: number) {
  let taps = path.taps;
  for (const [start, next] of path.routes ?? []) if (i >= start) taps = next;
  return taps;
}

function lastRoute(path: Path) {
  const routes = path.routes ?? [];
  return routes.length ? routes[routes.length - 1][0] : change;
}
const headphones = { name: 'headset', taps: headset };

function expectPlayback(played: ArrayBuffer[], queued: ArrayBuffer[]) {
  expect(played.length).toBe(queued.length);
  expect(played.every((chunk, i) => chunk === queued[i])).toBe(true);
}

async function trial(path: Path, onset?: number, gain = 1, baseline = false) {
  const h = await liveCall();
  const device = h.device();
  const socket = h.socket();
  const echoOnly = onset === undefined;
  const length = Math.max(assistant.length + samples(maxDelayMs), (onset ?? 0) + caller.length);
  const reference = new Float32Array(length);
  const clean = new Float32Array(length);
  const source = path.steady ? steadyVowel : assistant;
  const trim = onset === 0 ? samples(50) : 0;
  reference.set(source.subarray(path.steady ? 0 : trim));
  if (onset !== undefined) clean.set(caller.subarray(trim).map(x => x * gain), onset);
  const queued: ArrayBuffer[] = [];
  let cut: number | undefined;
  let sent = 0;
  const startTail = assistant.length - tail;
  function queue(i: number) {
    const chunk = floatToPcm16(reference.subarray(i, i + N));
    queued.push(chunk);
    socket.handlers.onAudio(chunk);
  }
  for (let i = 0; i < length; i += N) {
    if (path.laterReply && i === change) socket.say(end);
    if (echoOnly && i === startTail) {
      for (let j = i; j < assistant.length; j += N) queue(j);
      socket.say(end);
    } else if (i < (echoOnly ? startTail : assistant.length) && cut === undefined) {
      queue(i);
    }
    device.playing = i < assistant.length && !device.stops;
    const voice = clean.subarray(i, i + N);
    const taps = tapsAt(path, i);
    if (baseline) h.pair(voice);
    else h.pair(microphone(reference, i, taps, voice), reference.subarray(i, i + N));
    while (sent < socket.texts.length) {
      if (JSON.parse(socket.texts[sent++]).type === 'barge_in') cut = i / N;
    }
    if (device.stops && device.playing) reference.fill(0, i + N);
  }
  device.playing = false;
  h.capture(0, SPEECH_GATE_DEFAULTS.framesToClose * 2);
  const captured = Math.ceil(length / N) + SPEECH_GATE_DEFAULTS.framesToClose * 2;
  expect(h.problems).toEqual([]);
  expect(device.closes).toBe(0);
  if (echoOnly) {
    expect.soft(socket.speechControls(), 'echo opened the gate').toEqual([]);
    expect.soft(device.stops, 'echo stopped or cleared playback').toBe(0);
    expectPlayback(device.played, queued);
  } else {
    const reply = path.laterReply ? 2 : 1;
    const controls = socket.texts.map(text => JSON.parse(text));
    const openings = h.states.filter((s, i) => s.utterance === 'live' && h.states[i - 1]?.utterance !== 'live');
    expect(controls.filter(c => c.type === 'caller_started_speaking')).toHaveLength(openings.length);
    for (const type of ['barge_in', 'cut_quiet']) {
      expect(controls.filter(c => c.type === type)).toEqual(cut === undefined ? [] : [{ type, reply }]);
    }
    expect(device.stops).toBe(cut === undefined ? 0 : 1);
    if (cut !== undefined) {
      socket.say(end);
      const next = [1, 2, 3].map(x => new Int16Array(N).fill(x).buffer);
      const before = device.played.length;
      for (const chunk of next) socket.handlers.onAudio(chunk);
      expectPlayback(device.played.slice(before), next);
      expect(device.lastReply).toBe(reply + 1);
    }
  }
  h.runner.leave();
  return { cut, clean, audio: socket.audio, captured };
}

type Trial = Awaited<ReturnType<typeof trial>>;

const presenceLimit = 0.8;

function sentWords({ audio, clean, captured }: Trial, speakerRow: boolean) {
  const decoded = audio.map(pcm16ToFloat);
  const problems: string[] = [];
  const matches: number[] = [];
  let previous = { frame: -1, sent: -1 };
  let error = 0;
  let energy = 0;
  for (let frame = 0; frame * N < clean.length; frame++) {
    const voice = clean.subarray(frame * N, (frame + 1) * N);
    if (frameEnergy(voice) < SPEECH_GATE_DEFAULTS.threshold) continue;
    const expected = pcm16ToFloat(floatToPcm16(voice));
    const power = expected.reduce((sum, x) => sum + x * x, 0);
    let sent = previous.sent + 1;
    let pair = Infinity;
    for (; sent < decoded.length; sent++) {
      pair = decoded[sent].reduce((sum, x, j) => sum + (x - expected[j]) ** 2, 0);
      if (pair < presenceLimit * power) break;
    }
    if (sent === decoded.length) {
      problems.push(`caller frame ${frame} missing`);
      continue;
    }
    if (sent - previous.sent > frame - previous.frame) problems.push(`extra socket frames before caller frame ${frame}`);
    if (!speakerRow && pair >= 0.01 * power) problems.push(`caller frame ${frame} altered by ${pair / power}`);
    matches.push(sent);
    error += pair;
    energy += power;
    previous = { frame, sent };
  }
  if (decoded.length - previous.sent > captured - previous.frame) problems.push('extra socket frames after the last caller frame');
  if (speakerRow && error >= 0.02 * energy) problems.push(`trial error ${error / energy}`);
  if (!matches.length && !problems.length) problems.push('no labelled caller frame');
  return { problems, matches };
}

function checkWords(actual: Trial, speakerRow: boolean) {
  expect(sentWords(actual, speakerRow).problems, 'caller words on the socket').toEqual([]);
}

it('rejects a dropped, duplicated or swapped caller frame', async () => {
  const base = await trial(headphones, samples(1200), 0.5, true);
  const { problems, matches } = sentWords(base, false);
  expect(problems).toEqual([]);
  for (const at of [matches[Math.floor(matches.length / 2)], matches[matches.length - 1]]) {
    const edits = {
      drop: (a: ArrayBuffer[]) => a.splice(at, 1),
      duplicate: (a: ArrayBuffer[]) => a.splice(at, 0, a[at]),
      swap: (a: ArrayBuffer[]) => a.splice(at, 2, a[at + 1], a[at]),
    };
    for (const [name, edit] of Object.entries(edits)) {
      const audio = base.audio.slice();
      edit(audio);
      expect(sentWords({ ...base, audio }, false).problems, `${name} at socket frame ${at}`).not.toEqual([]);
    }
  }
});

it('documents 620 ms as outside the supported delay range', () => {
  expect(samples(maxDelayMs)).toBe(15 * N);
  expect(samples(620)).toBeGreaterThan(samples(maxDelayMs));
});

for (const path of [...paths, ...changes, ...delayChanges]) {
  it.skipIf(skipRedWitnesses && path.taps.length > 1)(`echo alone: ${path.name}`, async () => {
    await trial(path);
  });
}

it('cuts once and plays the next reply in order', async () => {
  const actual = await trial(headphones, samples(1200), 0.5);
  expect(actual.cut).toBeDefined();
});

const onsets = Array.from({ length: 21 }, (_, i) => samples(600 + 100 * i));
const overlaps: { path: Path; onset: number; gain: number }[] = [0.5, 1].flatMap(gain => [
  ...[...paths, headphones].flatMap(path => onsets.map(onset => ({ path, onset, gain }))),
  ...[...changes, ...delayChanges].map(path => ({ path, onset: lastRoute(path), gain })),
  { path: headphones, onset: 0, gain },
  { path: { ...headphones, name: 'steady headset', steady: true }, onset: 0, gain },
  { path: { name: 'early', taps: speaker }, onset: samples(560), gain },
]);

const gaps: number[] = [];
for (const { path, onset, gain } of overlaps) {
  it.skipIf(skipRedWitnesses)(`${path.name} at sample ${onset}, level ${gain}`, async () => {
    const base = await trial(path, onset, gain, true);
    const actual = await trial(path, onset, gain);
    expect.soft(actual.cut !== undefined, `cut ${actual.cut} vs baseline ${base.cut}`).toBe(base.cut !== undefined);
    if (actual.cut !== undefined && base.cut !== undefined) {
      const gap = Math.abs(actual.cut - base.cut);
      gaps.push(gap);
      expect.soft((actual.cut + 1) * N).toBeGreaterThan(onset);
      expect.soft(gap, `cut ${actual.cut} vs baseline ${base.cut}`).toBeLessThanOrEqual(4);
    }
    checkWords(actual, Boolean(path.taps.length || path.routes?.some(([, taps]) => taps.length)));
  });
}

function median(values: number[]) {
  return values.sort((a, b) => a - b)[Math.floor(values.length / 2)];
}

afterAll(() => {
  if (gaps.length) expect(median(gaps), 'median cut gap in frames').toBeLessThanOrEqual(2);
});

it.skipIf(skipRedWitnesses)('capture costs at most 20 ms per frame', async () => {
  const frames = Array.from({ length: 250 }, (_, f) => {
    const i = (f * N) % assistant.length;
    return { mic: microphone(assistant, i, speaker, new Float32Array(N)), ref: assistant.subarray(i, i + N) };
  });
  const times = [];
  for (let run = 0; run < 5; run++) {
    const h = await liveCall();
    const start = performance.now();
    for (const { mic, ref } of frames) h.pair(mic, ref);
    times.push((performance.now() - start) / frames.length);
    h.runner.leave();
  }
  expect(median(times)).toBeLessThanOrEqual(20);
}, 30_000);
