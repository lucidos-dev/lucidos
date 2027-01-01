import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { SAMPLE_RATE_HZ } from '../pcm';
import type { AudioDevice, CallPorts } from '../ports';

const NOTHING = (): void => undefined;
const A_LITTLE_AUDIO = new Int16Array([2_000, 2_000]).buffer;

function graphNode() {
  return { connect: vi.fn<(target: unknown) => void>(), disconnect: NOTHING };
}

let contexts: FakeAudioContext[] = [];
let rates: number | undefined;
let worklets: FakeWorkletNode[] = [];

class FakeAudioContext {
  readonly sampleRate: number;
  state: 'suspended' | 'running' | 'closed' = 'suspended';
  currentTime = 0;
  destination = graphNode();
  audioWorklet = { addModule: vi.fn<(url: string) => Promise<void>>().mockResolvedValue(undefined) };
  source = graphNode();
  gains: ReturnType<FakeAudioContext['makeGain']>[] = [];
  chunks: ReturnType<FakeAudioContext['makeChunk']>[] = [];

  constructor(options?: { sampleRate?: number }) {
    this.sampleRate = rates ?? options?.sampleRate ?? 44_100;
    contexts.push(this);
  }

  private live(): void {
    if (this.state === 'closed') throw new Error('InvalidStateError: context is closed');
  }

  resume(): Promise<void> {
    this.live();
    this.state = 'running';
    return Promise.resolve();
  }

  close(): Promise<void> {
    this.live();
    this.state = 'closed';
    return Promise.resolve();
  }

  createMediaStreamSource(): unknown {
    this.live();
    return this.source;
  }

  createGain() {
    this.live();
    const node = this.makeGain();
    this.gains.push(node);
    return node;
  }

  private makeGain() {
    const gain = {
      value: 1,
      cancelScheduledValues: NOTHING,
      setValueAtTime: NOTHING,
      linearRampToValueAtTime: NOTHING,
    };
    return { gain, ...graphNode() };
  }

  createBuffer(): unknown {
    this.live();
    return { copyToChannel: NOTHING };
  }

  createBufferSource(): unknown {
    this.live();
    const node = this.makeChunk();
    this.chunks.push(node);
    return node;
  }

  private makeChunk() {
    return { buffer: null, onended: null, start: NOTHING, stop: NOTHING, ...graphNode() };
  }
}

class FakeWorkletNode {
  port: { onmessage: ((event: MessageEvent) => void) | null } = { onmessage: null };
  connect = graphNode().connect;
  disconnect = NOTHING;

  constructor() {
    worklets.push(this);
  }
}

let mics: { grant: () => void; refuse: (err: unknown) => void; stop: () => void }[] = [];

function getUserMedia(): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const stop = vi.fn();
    mics.push({
      grant: () => resolve({ getTracks: () => [{ stop }] }),
      refuse: reject,
      stop,
    });
  });
}

function speaks(device: AudioDevice): boolean {
  try {
    device.play(A_LITTLE_AUDIO, 0);
    return true;
  } catch {
    return false;
  }
}

describe('one context per call', () => {
  let ports: CallPorts;

  beforeEach(async () => {
    contexts = [];
    mics = [];
    rates = undefined;
    worklets = [];
    vi.stubGlobal('AudioContext', FakeAudioContext);
    vi.stubGlobal('AudioWorkletNode', FakeWorkletNode);
    vi.stubGlobal('navigator', { mediaDevices: { getUserMedia } });
    vi.resetModules();
    ({ browserPorts: ports } = await import('../ports'));
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('creates and resumes the context before the press handler returns', async () => {
    ports.prime();
    expect(contexts).toHaveLength(1);
    expect(contexts[0].state).toBe('running');
    const opening = ports.openAudio(NOTHING, null);
    expect(contexts).toHaveLength(1);
    expect(contexts[0].sampleRate).toBe(SAMPLE_RATE_HZ);
    mics[0].grant();
    await (await opening).close();
  });

  it('keeps the capture worklet blob URL fetchable across consecutive openAudio calls', async () => {
    const first = ports.openAudio(NOTHING, null);
    mics[0].grant();
    await (await first).close();

    const second = ports.openAudio(NOTHING, null);
    mics[1].grant();
    await (await second).close();

    const firstUrl = contexts[0].audioWorklet.addModule.mock.calls[0]?.[0];
    const secondUrl = contexts[1].audioWorklet.addModule.mock.calls[0]?.[0];
    expect(firstUrl).toMatch(/^blob:/);
    expect(secondUrl).toBe(firstUrl);
    const source = await fetch(secondUrl!).then((response) => response.text());
    expect(source).toContain('registerProcessor');
  });

  it('refuses a browser that ignores the requested rate before opening the microphone', async () => {
    rates = 48_000;
    const opening = ports.openAudio(NOTHING, null);
    expect(mics).toHaveLength(0);
    await expect(opening).rejects.toThrow(/48000.*24000/);
    ports.release();
  });

  it('keeps the capture worklet connected to the destination through a muted gain', async () => {
    const opening = ports.openAudio(NOTHING, null);
    mics[0].grant();
    const device = await opening;
    const [context] = contexts;
    const [muted, speaker] = context.gains;
    const [capture] = worklets;
    expect(context.source.connect.mock.calls[0]?.[0]).toBe(capture);
    expect(capture.connect.mock.calls[0]?.[0]).toBe(muted);
    expect(muted.gain.value).toBe(0);
    expect(muted.connect.mock.calls[0]?.[0]).toBe(context.destination);

    device.play(A_LITTLE_AUDIO, 0);
    device.play(A_LITTLE_AUDIO, 0);
    expect(context.chunks).toHaveLength(2);
    for (const chunk of context.chunks) {
      expect(chunk.connect.mock.calls[0]?.[0]).toBe(speaker);
    }
    await device.close();
  });

  it.each(['worklet load', 'context resume', 'gain connection'])('stops the stream when %s fails', async (step) => {
    const opening = ports.openAudio(NOTHING, null);
    const [context] = contexts;
    const failure = new Error(step);
    if (step === 'worklet load') context.audioWorklet.addModule.mockRejectedValueOnce(failure);
    if (step === 'context resume') vi.spyOn(context, 'resume').mockRejectedValueOnce(failure);
    if (step === 'gain connection') {
      const createGain = context.createGain.bind(context);
      vi.spyOn(context, 'createGain').mockImplementation(() => {
        const node = createGain();
        node.connect.mockImplementationOnce(() => { throw failure; });
        return node;
      });
    }
    mics[0].grant();
    await expect(opening).rejects.toThrow();
    expect(mics[0].stop).toHaveBeenCalledOnce();
    ports.release();
  });

  it('a stale call closing its device leaves a live call speaking', async () => {
    ports.prime();
    const stale = ports.openAudio(NOTHING, null);
    const live = ports.openAudio(NOTHING, null);
    expect(mics).toHaveLength(2);

    mics[1].grant();
    const liveDevice = await live;
    mics[0].grant();
    const staleDevice = await stale;

    await staleDevice.close();

    expect(speaks(liveDevice)).toBe(true);
  });

  it('a call on its own context never retires the primed one', async () => {
    ports.prime();
    const first = ports.openAudio(NOTHING, null);
    mics[0].grant();
    const firstDevice = await first;

    ports.prime();
    const second = ports.openAudio(NOTHING, null);
    mics[1].grant();
    const secondDevice = await second;

    await firstDevice.close();
    ports.release();

    expect(speaks(secondDevice)).toBe(true);
  });

  it('a refused microphone hands the woken context back', async () => {
    ports.prime();
    const refused = ports.openAudio(NOTHING, null);
    mics[0].refuse(new Error('NotAllowedError'));
    await expect(refused).rejects.toThrow();

    ports.release();

    expect(contexts).toHaveLength(1);
    expect(contexts[0].state).toBe('closed');
  });
});
