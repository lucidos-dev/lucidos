import { EASING_DISCLOSURE, FADE_REACH, disclosureDurationMs, rollCap } from './disclosureMotion';

let queuedRolls: (() => () => void)[] | null = null;

function rollAfterCommit(measure: () => () => void): void {
  if (!queuedRolls) {
    const rolls: (() => () => void)[] = [];
    queuedRolls = rolls;
    queueMicrotask(() => {
      queuedRolls = null;
      const starts = rolls.map(read => read());
      for (const start of starts) start();
    });
  }
  queuedRolls.push(measure);
}

type RollOptions = {
  durationScale: number | (() => number);
  isReducedMotion: () => boolean;
};

type TransitionOptions = {
  open: boolean;
  instant?: boolean;
  onRolling?: (rolling: boolean) => void;
  onSettled: () => void;
};

export function createDisclosureRoll({ durationScale, isReducedMotion }: RollOptions) {
  let running: Animation[] = [];
  let generation = 0;

  function cancel(): void {
    generation++;
    clearAnimations();
  }

  function clearAnimations(): void {
    for (const animation of running) animation.cancel();
    running = [];
  }

  function canAnimate(instant = false): boolean {
    return !instant && !isReducedMotion() && typeof HTMLElement.prototype.animate === 'function';
  }

  function transition(box: HTMLElement, content: HTMLElement, { open, instant, onRolling, onSettled }: TransitionOptions): void {
    const toggle = ++generation;
    const reportRolling = onRolling ?? ((rolling: boolean) => box.classList.toggle('is-rolling', rolling));
    const settle = () => {
      if (generation !== toggle) return;
      clearAnimations();
      reportRolling(false);
      onSettled();
    };
    if (!canAnimate(instant)) {
      settle();
      return;
    }
    reportRolling(true);

    rollAfterCommit(() => {
      if (generation !== toggle) return () => {};
      if (!box.isConnected || !content.isConnected || !canAnimate(instant)) return settle;
      const rect = box.getBoundingClientRect();
      const interrupted = running.length > 0;
      const viewportHeight = box.ownerDocument.defaultView?.innerHeight ?? 0;
      if (!interrupted && (rect.bottom <= 0 || rect.top >= viewportHeight)) return settle;
      const height = content.getBoundingClientRect().height;
      const from = interrupted ? rect.height : open ? 0 : height;
      const fromOpacity = interrupted ? getComputedStyle(content).opacity : open ? '0' : '1';
      const to = open ? height : 0;
      const roll = rollCap(height, rect.top, viewportHeight);
      const offset = (h: number) => (height > 0 ? -roll * (1 - h / height) : 0);
      const timing: KeyframeAnimationOptions = {
        duration: disclosureDurationMs(roll) * (typeof durationScale === 'function' ? durationScale() : durationScale),
        easing: EASING_DISCLOSURE,
        fill: open ? 'none' : 'forwards',
      };
      const frame = (h: number): Keyframe => ({ height: `${h}px`, [FADE_REACH]: `${-offset(h)}px` });

      return () => {
        if (generation !== toggle) return;
        clearAnimations();
        running = [
          box.animate([frame(from), frame(to)], timing),
          content.animate([
            { transform: `translateY(${offset(from)}px)`, opacity: fromOpacity },
            { transform: `translateY(${offset(to)}px)`, opacity: open ? '1' : '0' },
          ], timing),
        ];
        void Promise.all(running.map(animation => animation.finished)).then(settle, settle);
      };
    });
  }

  return { canAnimate, transition, cancel };
}
