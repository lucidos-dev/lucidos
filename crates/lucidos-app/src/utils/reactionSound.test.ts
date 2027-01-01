// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { preferences } from '../store/store';
import { voiceCall } from '../store/voiceCall';
import { CALL_IDLE } from '../voice/callIdle';

let starts: number[];
let unlocked: boolean;
let release: () => void;
let visibility: DocumentVisibilityState;
let frame: () => void;

class FakeContext {
  state: AudioContextState = 'suspended';
  currentTime = 0;
  destination = {};
  resume() {
    return new Promise<void>(resolve => {
      release = () => { this.state = 'running'; resolve(); };
      if (unlocked) release();
    });
  }
  suspend() { this.state = 'suspended'; return Promise.resolve(); }
  param() { return { setValueCurveAtTime() {}, setValueAtTime() {}, exponentialRampToValueAtTime() {} }; }
  createGain() { return { gain: this.param(), connect: (next: unknown) => next }; }
  createOscillator() {
    return { frequency: this.param(), connect: (next: unknown) => next, start: (at: number) => starts.push(at), stop() {} };
  }
}

async function sound() {
  vi.resetModules();
  return import('./reactionSound');
}

function prefer(data: Record<string, string>) {
  preferences.value = { status: 'loaded', data };
}

beforeEach(() => {
  vi.useFakeTimers();
  starts = [];
  unlocked = true;
  visibility = 'visible';
  frame = () => {};
  vi.stubGlobal('AudioContext', FakeContext);
  vi.stubGlobal('requestAnimationFrame', (run: () => void) => { frame = run; return 1; });
  vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility);
  vi.doMock('../store/voiceCall', () => ({ voiceCall }));
  vi.doMock('../store/actions/preferences', () => ({
    currentReactionSounds: () => preferences.value.status === 'loaded' && preferences.value.data.reaction_sounds !== 'false',
  }));
  prefer({});
  voiceCall.value = CALL_IDLE;
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.doUnmock('../store/voiceCall');
  vi.doUnmock('../store/actions/preferences');
  preferences.value = { status: 'not-loaded' };
});

it('plays at most one cue in a frame', async () => {
  const { playReactionSound } = await sound();
  await Promise.all([playReactionSound('removed'), playReactionSound('removed')]);
  expect(starts).toHaveLength(1);
  frame();
  await playReactionSound('own');
  expect(starts).toHaveLength(3);
});

it.each([
  ['the setting is off', () => prefer({ reaction_sounds: 'false' })],
  ['the page is hidden', () => { visibility = 'hidden'; }],
  ['a voice call is on', () => { voiceCall.value = { ...CALL_IDLE, phase: 'listening' }; }],
])('stays silent while %s', async (_when, arrange) => {
  const { playReactionSound } = await sound();
  arrange();
  await playReactionSound('own');
  expect(starts).toEqual([]);
});

it('skips a blocked cue and never replays it after a late unlock', async () => {
  const { playReactionSound, UNLOCK_GRACE_MS } = await sound();
  unlocked = false;
  const blocked = playReactionSound('arrival');
  await vi.advanceTimersByTimeAsync(UNLOCK_GRACE_MS);
  await blocked;
  release();
  await vi.advanceTimersByTimeAsync(0);
  expect(starts).toEqual([]);
});

it('stays silent on a browser without Web Audio', async () => {
  vi.stubGlobal('AudioContext', undefined);
  const { playReactionSound } = await sound();
  await expect(playReactionSound('own')).resolves.toBeUndefined();
});

it('unlocks on the first gesture, silently, and then stops listening', async () => {
  const { unlockReactionSoundOnFirstGesture } = await sound();
  const resume = vi.spyOn(FakeContext.prototype, 'resume');
  unlockReactionSoundOnFirstGesture();
  document.dispatchEvent(new Event('pointerup'));
  await vi.advanceTimersByTimeAsync(0);
  document.dispatchEvent(new Event('pointerup'));
  expect(resume).toHaveBeenCalledTimes(1);
  expect(starts).toEqual([]);
});

it('rests the audio device once the cue is over', async () => {
  const suspend = vi.spyOn(FakeContext.prototype, 'suspend');
  const { playReactionSound, REST_AFTER_MS } = await sound();
  await playReactionSound('own');
  expect(suspend).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(REST_AFTER_MS);
  expect(suspend).toHaveBeenCalledTimes(1);
});
