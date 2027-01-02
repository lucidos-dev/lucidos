import { CAPTURE_FRAME_SAMPLES } from './pcm';
import { pageState } from '../store/workspaceState';

export const CAPTURE_WORKLET_NAME = 'lucidos-capture';

export const CAPTURE_WORKLET_SOURCE = `
class LucidosCapture extends AudioWorkletProcessor {
  constructor() {
    super();
    this.frame = new Float32Array(${CAPTURE_FRAME_SAMPLES});
    this.speaker = new Float32Array(this.frame.length);
    this.filled = 0;
  }

  process(inputs) {
    const channel = inputs[0] && inputs[0][0];
    if (!channel) return true;
    const reference = inputs[1] && inputs[1][0];
    let read = 0;
    while (read < channel.length) {
      const take = Math.min(channel.length - read, this.frame.length - this.filled);
      this.frame.set(channel.subarray(read, read + take), this.filled);
      if (reference) this.speaker.set(reference.subarray(read, read + take), this.filled);
      else this.speaker.fill(0, this.filled, this.filled + take);
      this.filled += take;
      read += take;
      if (this.filled === this.frame.length) {
        this.port.postMessage([this.frame, this.speaker]);
        this.filled = 0;
      }
    }
    return true;
  }
}

registerProcessor(${JSON.stringify(CAPTURE_WORKLET_NAME)}, LucidosCapture);
`;

const cached = pageState<string | null>(null);

export function captureWorkletUrl(): string {
  if (cached.current === null) {
    cached.current = URL.createObjectURL(
      new Blob([CAPTURE_WORKLET_SOURCE], { type: 'text/javascript' }),
    );
  }
  return cached.current;
}
