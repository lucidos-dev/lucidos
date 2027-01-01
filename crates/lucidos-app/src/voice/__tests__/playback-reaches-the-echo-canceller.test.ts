// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { browserPorts } from '../ports';
import { PLAYBACK_FALLBACK } from '../refusals';

vi.mock('../captureWorklet', async original => ({
  ...await original<object>(), captureWorkletUrl: () => 'blob:worklet',
}));

class Node {
  outputs = new Map<unknown, number>();
  connect(to: unknown, _output = 0, input = 0) { this.outputs.set(to, input); }
  disconnect(to?: unknown) { if (to) this.outputs.delete(to); else this.outputs.clear(); }
}
class Gain extends Node {
  gain = { value: 1, cancelScheduledValues: vi.fn(), setValueAtTime: vi.fn(), linearRampToValueAtTime: vi.fn() };
}
class Worklet extends Node {
  port = {};
}
class Context {
  sampleRate = 24000;
  currentTime = 0;
  destination = new Node();
  audioWorklet = { addModule: vi.fn() };
  createMediaStreamSource = () => new Node();
  createMediaStreamDestination = vi.fn(() => ({ stream: { getTracks: () => [{ stop: stopTrack }] } }));
  createGain = () => speaker = new Gain();
  createBuffer = () => ({ copyToChannel: vi.fn() });
  createBufferSource = () => chunk = Object.assign(new Node(), { start: vi.fn(), stop: vi.fn() });
  resume = vi.fn();
  close = async () => {};
  constructor() { context = this; }
}
let context: Context;
let chunk: Node & { onended?: () => void };
let speaker: Gain;
const stopTrack = vi.fn();
const notice = vi.fn();
const event = vi.fn();
const open = (signal?: AbortSignal) => browserPorts.openAudio(vi.fn(), null, vi.fn(), signal, undefined, notice, event);
const pcm = new Int16Array(2400).fill(2000).buffer;
let element: HTMLAudioElement;
beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('AudioContext', Context);
  vi.stubGlobal('AudioWorkletNode', Worklet);
  vi.stubGlobal('navigator', { mediaDevices: { getUserMedia: async () => ({ getTracks: () => [] }) } });
  vi.stubGlobal('lucidosVoicePlaybackSink', 'element');
  vi.spyOn(HTMLMediaElement.prototype, 'play').mockImplementation(async function (this: HTMLAudioElement) { element = this; });
  vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(function (this: HTMLAudioElement) { this.dispatchEvent(new Event('pause')); });
});
afterEach(() => {
  vi.restoreAllMocks(); vi.clearAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers();
});
function expectRoute(output: unknown) {
  expect(speaker.outputs.size).toBe(2);
  expect(speaker.outputs.get(output)).toBe(0);
  expect([...speaker.outputs].find(([node]) => node instanceof Worklet)?.[1]).toBe(1);
}
it('leaves ordinary calls on the context', async () => {
  vi.stubGlobal('lucidosVoicePlaybackSink', undefined);
  const device = await open();
  expect(context.createMediaStreamDestination).not.toHaveBeenCalled();
  expectRoute(context.destination);
  expect(event).toHaveBeenCalledWith('context');
  await device.close();
});
it('plays only the speaker stream and disarms before closing', async () => {
  const device = await open();
  const dest = context.createMediaStreamDestination.mock.results[0].value;
  expectRoute(dest);
  expect(element.srcObject).toBe(dest.stream);
  expect(element.hidden && element.isConnected && element.autoplay && element.hasAttribute('playsinline')).toBe(true);
  await device.close();
  expect(element.isConnected).toBe(false);
  expect(element.srcObject).toBeNull();
  expect(stopTrack).toHaveBeenCalledOnce();
  expect(notice).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
});
it.each(['unsupported', 'refused', 'timeout'])('falls back on startup: %s', async reason => {
  if (reason === 'unsupported') vi.stubGlobal('AudioContext', class extends Context {
    constructor() { super(); Reflect.deleteProperty(this, 'createMediaStreamDestination'); }
  });
  if (reason === 'refused') vi.mocked(HTMLMediaElement.prototype.play).mockRejectedValueOnce(new Error());
  if (reason === 'timeout') vi.mocked(HTMLMediaElement.prototype.play).mockReturnValueOnce(new Promise(() => {}));
  const opening = open();
  await vi.advanceTimersByTimeAsync(1000);
  const device = await opening;
  expectRoute(context.destination);
  expect(device.notes).toEqual([PLAYBACK_FALLBACK]);
  expect(document.querySelector('audio')).toBeNull();
  await device.close();
});
it.each(['pause', 'error', 'stall', 'tail'])('switches once on %s', async reason => {
  const device = await open();
  vi.advanceTimersByTime(1000);
  expect(notice).not.toHaveBeenCalled();
  device.play(pcm, 1);
  if (reason === 'tail') chunk.onended?.();
  if (reason === 'stall' || reason === 'tail') vi.advanceTimersByTime(500);
  else element.dispatchEvent(new Event(reason));
  expectRoute(context.destination);
  element.dispatchEvent(new Event('pause'));
  expect(notice.mock.calls).toEqual([[PLAYBACK_FALLBACK]]);
  expect(event.mock.calls.flat()).toEqual(reason === 'tail' ? ['element', 'drain', 'context'] : ['element', 'context']);
  await device.close();
});
it('abandons pending play without reconnecting on a late resolution', async () => {
  const controller = new AbortController();
  let finish!: () => void;
  vi.mocked(HTMLMediaElement.prototype.play).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  const opening = open(controller.signal);
  await vi.advanceTimersByTimeAsync(0);
  controller.abort();
  await expect(opening).rejects.toThrow();
  finish();
  await Promise.resolve();
  expect(document.querySelector('audio')).toBeNull();
  expect(speaker.outputs.has(context.destination)).toBe(false);
  expect(stopTrack).toHaveBeenCalledOnce();
  expect(notice).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
});
