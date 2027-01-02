import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { CAPTURE_FRAME_MS, CUT_LOUD_FRAMES } from './call';
import { harness, liveCall, THREAD } from './callHarness';
import { SPEECH_GATE_DEFAULTS } from './speechGate';

beforeEach(() => {
  vi.spyOn(console, 'debug').mockImplementation(() => {});
});
afterEach(() => { vi.restoreAllMocks(); });
function entries() {
  return vi.mocked(console.debug).mock.calls.flatMap(([label, line]) =>
    label === '[Voice] Echo levels' ? JSON.parse(line) as unknown[] : []);
}
it('batches one second of raw loudness, even for rejected echo', async () => {
  const h = await liveCall();
  const speaker = Float32Array.from({ length: 960 }, (_, i) => i % 2 ? -0.5 : 0.5);
  const count = 1000 / CAPTURE_FRAME_MS;
  for (let i = 0; i < count; i++) h.pair(speaker.map(x => x / 2), speaker);
  const raw = entries().filter(entry => Array.isArray(entry) && entry[1] === 'raw');
  expect(raw).toEqual(Array.from({ length: count }, (_, i) => [i + 1, 'raw', 0.25, 0.5]));
  expect(entries()).not.toContainEqual([expect.any(Number), 'open']);
});
it('logs opening without a cut and flushes the final partial second', async () => {
  const h = await liveCall();
  h.speak();
  h.socket().handlers.onClose();
  expect(entries()).toContainEqual([SPEECH_GATE_DEFAULTS.framesToOpen, 'open']);
  expect(entries()).not.toContainEqual([expect.any(Number), 'armed']);
});
it.each(['local', 'barge_in', 'none'])('logs the actual cut outcome: %s', async outcome => {
  const h = await liveCall();
  h.socket().handlers.onAudio(new ArrayBuffer(8));
  h.device().playing = true;
  if (outcome === 'local') h.socket().say({ type: 'talker_turn_ended' });
  h.speak();
  if (outcome === 'none') h.device().playing = false;
  h.speak(CUT_LOUD_FRAMES - SPEECH_GATE_DEFAULTS.framesToOpen);
  h.socket().handlers.onClose();
  expect(entries()).toContainEqual([SPEECH_GATE_DEFAULTS.framesToOpen, 'armed']);
  expect(entries()).toContainEqual([CUT_LOUD_FRAMES, 'sustained', outcome]);
});
it('reports both startup notices and ignores stale mid-call notices', async () => {
  const h = harness({ notes: ['mic', 'speaker'] });
  h.runner.press(THREAD);
  await Promise.resolve(); await Promise.resolve();
  expect(h.problems).toEqual(['mic', 'speaker']);
  const device = h.device();
  device.notice?.('fallback');
  h.socket().handlers.onAudio(new ArrayBuffer(8));
  expect(device.played).toHaveLength(1);
  h.socket().handlers.onClose();
  const before = [...h.problems];
  device.notice?.('stale');
  expect(before).toContain('fallback');
  expect(h.problems).toEqual(before);
});
