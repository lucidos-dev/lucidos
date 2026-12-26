import type { PlaybackEvent } from './ports';
import { frameEnergy } from './speechGate';

type Decision = [PlaybackEvent | 'armed' | 'dropped' | 'open' | 'close']
  | ['reply' | 'classified', number]
  | ['sustained', 'local' | 'barge_in' | 'none'];

// INVARIANT: Voice echo loudness log and playback sink switch in docs/temporary-measures.md. Keep only levels and decisions.
export function echoLevelLog(frameMs: number) {
  let index = 0;
  const entries: [number, ...Decision | ['raw', number, number]][] = [];
  function flush() {
    if (!entries.length) return;
    console.debug('[Voice] Echo levels', JSON.stringify(entries));
    entries.length = 0;
  }
  return {
    event(...decision: Decision) { entries.push([index, ...decision]); },
    raw(mic: Float32Array, speaker?: Float32Array) {
      entries.push([++index, 'raw', frameEnergy(mic), speaker ? frameEnergy(speaker) : 0]);
    },
    endFrame() { if ((index * frameMs) % 1000 === 0) flush(); },
    flush,
  };
}
